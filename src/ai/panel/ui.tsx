import { HereIcon } from '../../components/Icon';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useChanges } from './api';
import { useCopy } from '../../components/AttemptLog';

/** Data a page reads, read again whenever one of `kinds` changes: the value, why it could not be
 *  read, and a way to read it again now. Answers for an older read are dropped. */
export function useLoad<T>(load: () => Promise<T>, kinds: string[], deps: unknown[] = []) {
  const [value, setValue] = useState<T | null>(null);
  const [error, setError] = useState('');
  const seq = useRef(0);
  const latest = useRef(load);
  latest.current = load;
  const run = async () => {
    const n = ++seq.current;
    try {
      const v = await latest.current();
      if (n === seq.current) {
        setValue(v);
        setError('');
      }
    } catch (e) {
      if (n === seq.current) setError((e as Error).message);
    }
  };
  useEffect(() => {
    void run();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  useChanges(kinds, () => void run());
  return { value, error, reload: run, setError };
}

export function ErrorLine({ error }: { error: string }) {
  if (!error) return null;
  return (
    <div className="status bad">
      <span role="status">{error}</span>
    </div>
  );
}

/** A page's name, with the icon it has in the list of pages. */
export function PageTitle({ children }: { children: ReactNode }) {
  return (
    <h2 className="page-title">
      <HereIcon />
      {children}
    </h2>
  );
}

/** An empty list or an unpicked item: a title and what to do. */
export function Blank({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="tasks-empty">
      <HereIcon large />
      <div className="tasks-empty-title">{title}</div>
      {children && <div className="hint">{children}</div>}
    </div>
  );
}

/** Who did it, as a small mark: the assistant's work stands out. */
export function ByMark({ by }: { by: string }) {
  return by === 'assistant' ? (
    <span className="task-ai" title="By the AI assistant">
      AI
    </span>
  ) : null;
}

/** A text the user edits, saved when the field is left (kept locally while typing, so an update
 *  from elsewhere does not overwrite what is being typed). `save` may say how it went: `false`
 *  (refused: the text stays for the user to fix, beside the error) or `'reset'` (back to what is
 *  saved, e.g. an empty title). */
export function useDraft(value: string, save: (v: string) => unknown) {
  const [draft, setDraft] = useState(value);
  const editing = useRef(false);
  const refused = useRef(false);
  useEffect(() => {
    if (!editing.current && !refused.current) setDraft(value);
  }, [value]);
  const settle = (r: unknown) => {
    if (r === 'reset') {
      refused.current = false;
      setDraft(value);
    } else refused.current = r === false;
  };
  return {
    value: draft,
    onFocus: () => (editing.current = true),
    onChange: (e: { target: { value: string } }) => {
      refused.current = false;
      setDraft(e.target.value);
    },
    onBlur: () => {
      editing.current = false;
      if (draft === value) return;
      const r = save(draft);
      if (r instanceof Promise) void r.then(settle);
      else settle(r);
    },
  };
}

/** An item edited in place: each change shown at once and sent; what the server says next
 *  replaces it, but not while changes are still on their way (one would undo another); a change
 *  refused goes back alone, the others stay. `save` says whether it was kept. */
export function useSaver<T extends { updatedAt: string }>(kept: T, send: (change: Record<string, unknown>) => Promise<unknown>) {
  const [local, setLocal] = useState<Partial<T>>({});
  const saving = useRef(0);
  useEffect(() => {
    if (!saving.current) setLocal({});
  }, [kept.updatedAt]);
  const [error, setError] = useState('');
  const save = async (change: Record<string, unknown>): Promise<boolean> => {
    setLocal((l) => ({ ...l, ...(change as Partial<T>) }));
    saving.current++;
    try {
      await send(change);
      setError('');
      return true;
    } catch (e) {
      setLocal((l) => Object.fromEntries(Object.entries(l).filter(([k]) => !(k in change))) as Partial<T>);
      setError((e as Error).message);
      return false;
    } finally {
      saving.current--;
    }
  };
  return { item: { ...kept, ...local } as T, save, error, setError };
}

/** Text from the assistant or the user, shown as written: lines kept, nothing read as markup. */
export function Prose({ text, className = '' }: { text: string; className?: string }) {
  return <Markdown text={text} className={className} />;
}

/** HTML in what was written stays text: shown as typed, never run or rendered as markup. */
function htmlAsText() {
  const walk = (n: { type: string; children?: unknown[] }) => {
    if (n.type === 'html') n.type = 'text';
    (n.children as (typeof n)[] | undefined)?.forEach(walk);
  };
  return walk;
}

type MdNode = { type: string; value?: string; children?: MdNode[] };

/** A single newline is a line break, as it was typed (a handoff's "Done: …" / "Next: …" lines),
 *  rather than Markdown's joining the lines into one paragraph. Code keeps its own lines. */
function lineBreaks() {
  const walk = (n: MdNode) => {
    if (!n.children) return;
    n.children = n.children.flatMap((c) => {
      if (c.type !== 'text' || !c.value?.includes('\n')) return (walk(c), [c]);
      return c.value.split(/\r?\n/).flatMap((part, i): MdNode[] => [...(i ? [{ type: 'break' }] : []), ...(part ? [{ type: 'text', value: part }] : [])]);
    });
  };
  return walk;
}

/** Text written as Markdown (what the assistant writes: headings, bold, lists, tables, code),
 *  shown formatted. Nothing in it runs: HTML shows as text, and a link is shown with where it
 *  goes rather than followed from inside Conduit. */
export function Markdown({ text, className = '' }: { text: string; className?: string }) {
  return (
    <div className={`md ${className}`}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm, htmlAsText, lineBreaks]}
        components={{
          a: ({ href, children }) => (
            <span className="md-link" title={href}>
              {children}
            </span>
          ),
          img: ({ alt, src }) => <span className="md-link" title={src}>{alt || src}</span>,
          table: ({ children }) => (
            <div className="md-table">
              <table>{children}</table>
            </div>
          ),
        }}
      >
        {text}
      </ReactMarkdown>
    </div>
  );
}

/** A long text the user and the assistant write in Markdown: shown formatted, and edited as text
 *  (Edit, or a double click); saved when the field is left, as `useDraft` does. Empty, it is the
 *  field at once. */
export function MarkdownField({
  id,
  label,
  value,
  save,
  rows = 8,
  placeholder,
  inputRef,
}: {
  id: string;
  /** what it is, for its Edit button (and the field, when no label names it) */
  label: string;
  value: string;
  save: (v: string) => unknown;
  rows?: number;
  placeholder?: string;
  /** the field, for a page that puts the cursor in it (a task just closed: how it was solved) */
  inputRef?: React.Ref<HTMLTextAreaElement>;
}) {
  const [editing, setEditing] = useState(false);
  // back to the formatted view once it is saved; refused, the text stays to be fixed
  const draft = useDraft(value, async (v) => {
    const r = await save(v);
    if (r !== false) setEditing(false);
    return r;
  });
  if (editing || !value.trim())
    return (
      <div className="md-field">
        <textarea
          id={id}
          ref={inputRef}
          aria-label={label}
          rows={rows}
          placeholder={placeholder}
          autoFocus={editing}
          {...draft}
          onBlur={() => {
            if (draft.value === value) setEditing(false);
            draft.onBlur();
          }}
        />
        <div className="hint m-0">Markdown: # heading, **bold**, - list, 1. steps, | table |, `code`</div>
      </div>
    );
  return (
    <div className="md-field md-view" onDoubleClick={() => setEditing(true)}>
      <button type="button" className="btn-ghost btn-sm md-edit" aria-label={`Edit ${label.toLowerCase()}`} onClick={() => setEditing(true)}>
        Edit
      </button>
      <Markdown text={value} />
    </div>
  );
}

/** A task's or a note's short number (T12, N3), copied with a click: what the user says to
 *  the assistant ("close T12", "change M7"). */
export function RefChip({ short }: { short: string }) {
  const [copied, copy] = useCopy();
  return (
    <button type="button" className="ref-chip" title={`Copy ${short}: tell the assistant "${short}" to have it change this one`} onClick={() => copy(short)}>
      {copied ? 'Copied' : short}
    </button>
  );
}

/** A date the user sets, saved once it is a whole date: typed year by year it passes through
 *  0002, 0020, 0202, none of them saved; cleared, it is saved as none. */
export function DateField({ id, value, onSave }: { id: string; value: string | null; onSave: (v: string | null) => void }) {
  const [draft, setDraft] = useState(value ?? '');
  useEffect(() => setDraft(value ?? ''), [value]);
  const whole = (v: string) => /^\d{4}-\d{2}-\d{2}$/.test(v) && Number(v.slice(0, 4)) >= 1900;
  const keep = (v: string) => {
    if (v === (value ?? '')) return;
    if (!v) onSave(null);
    else if (whole(v)) onSave(v);
  };
  return (
    <input
      id={id}
      type="date"
      value={draft}
      onChange={(e) => {
        setDraft(e.target.value);
        keep(e.target.value);
      }}
      onBlur={() => (whole(draft) || !draft ? keep(draft) : setDraft(value ?? ''))}
    />
  );
}

/** A picked option that is no longer offered (its topic renamed or deleted, its last item
 *  handled) goes back to the first one: a select cannot show a value it has no option for, and
 *  would show one thing while the page works on another. `options` null: not loaded yet. */
export function useResetWhenGone(value: string, options: string[] | null | undefined, reset: () => void) {
  const key = options?.join('\n');
  // judged when the options change (loaded, one gone), not when the value does: a value just
  // given (a topic renamed) is in the next options, not yet in these
  const now = useRef(value);
  now.current = value;
  useEffect(() => {
    if (options && now.current && !options.includes(now.current)) reset();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
}
