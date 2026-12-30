import { useEffect, useRef, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { call, openAiPage, sendFile, when, type Source, type SourcePage } from './api';
import { PageTitle, Blank, ErrorLine, useLoad } from './ui';

const KINDS: Record<string, string> = { pdf: 'PDF', picture: 'Picture', word: 'Word', sheet: 'Sheet', text: 'Text', web: 'Web page' };
/** What can be picked: what Conduit reads (`files::kind` in the backend). */
const TAKES = '.pdf,.png,.jpg,.jpeg,.heic,.heif,.tif,.tiff,.webp,.gif,.bmp,.docx,.docm,.xlsx,.xlsm,.xlsb,.xls,.ods,.csv,.tsv,.txt,.md,.markdown,.log,.json,.yaml,.yml,.toml,.xml,.html,.htm';

export function sizeOf(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  return kb < 1000 ? `${Math.round(kb)} KB` : `${(kb / 1024).toFixed(kb < 10240 ? 1 : 0)} MB`;
}

/** `F3P16` as its file and page; `F3` as its file. */
export function pageOf(ref: string | null): { file: number; n: number } | null {
  const m = /^F(\d+)(?:P(\d+))?$/.exec(ref ?? '');
  return m && { file: Number(m[1]), n: Number(m[2] ?? 1) };
}

/** The user's files: read by Conduit on this Mac, page by page, and answered from in Ask. Each is
 *  kept once; what was read stands beside the page itself, to hold one against the other. */
export default function SourcesPage({ focus = null }: { focus?: string | null }) {
  const files = useLoad(() => call<Source[]>('GET', '/sources'), ['sources']);
  const [at, setAt] = useState(() => pageOf(focus));
  useEffect(() => setAt(pageOf(focus)), [focus]);
  const [q, setQ] = useState('');
  const [sending, setSending] = useState<string[]>([]);
  const [said, setSaid] = useState<{ text: string; bad: boolean }[]>([]);
  const [over, setOver] = useState(false);
  const pick = useRef<HTMLInputElement>(null);
  const list = files.value ?? [];
  const shown = list.filter((f) => f.name.toLowerCase().includes(q.trim().toLowerCase()));
  const open = list.find((f) => f.id === at?.file) ?? null;

  const add = async (picked: File[]) => {
    if (sending.length || !picked.length) return;
    setSaid([]);
    setSending(picked.map((f) => f.name));
    // one after the other: each may be hundreds of MB
    for (const f of picked) {
      try {
        const r = await sendFile(f);
        if (r.had) setSaid((s) => [...s, { text: `${f.name} is already here, as ${r.file.ref} ${r.file.name}`, bad: false }]);
        if (picked.length === 1) setAt({ file: r.file.id, n: 1 });
      } catch (e) {
        setSaid((s) => [...s, { text: `${f.name}: ${(e as Error).message}`, bad: true }]);
      }
      setSending((s) => s.slice(1));
    }
    void files.reload();
  };
  return (
    <div className={`split ${at ? 'split-has-detail' : ''}`}>
      <div className="split-list">
        <PageTitle>Sources</PageTitle>
        <div
          className={`src-drop ${over ? 'src-over' : ''}`}
          onDragOver={(e) => {
            if (![...e.dataTransfer.types].includes('Files')) return;
            e.preventDefault();
            setOver(true);
          }}
          onDragLeave={() => setOver(false)}
          onDrop={(e) => {
            e.preventDefault();
            setOver(false);
            void add([...e.dataTransfer.files]);
          }}
        >
          <b>Drop files here</b>
          <span className="hint m-0">PDF, scans and photos, Word, Excel, text. Kept and read on this Mac; your assistants may read them, unless you hide one.</span>
          <button type="button" className="btn-primary btn-sm" disabled={!!sending.length} onClick={() => pick.current?.click()}>
            Choose files
          </button>
          <input
            ref={pick}
            type="file"
            multiple
            hidden
            accept={TAKES}
            aria-label="Files to add"
            onChange={(e) => {
              void add([...(e.target.files ?? [])]);
              e.target.value = '';
            }}
          />
        </div>
        <button type="button" className="btn-secondary btn-sm" onClick={() => openAiPage('web')}>
          Web pages: add them under Web
        </button>
        {!!sending.length && (
          <div className="hint m-0" role="status">
            Adding {sending[0]}
            {sending.length > 1 ? ` and ${sending.length - 1} more` : ''}…
          </div>
        )}
        {said.map((s) => (
          <div key={s.text} className={`status ${s.bad ? 'bad' : 'ok'}`} role="status">
            {s.text}
          </div>
        ))}
        <ErrorLine error={files.error} />
        {list.length > 5 && <input className="tasks-search" aria-label="Find a file" placeholder="Find a file by its name…" value={q} onChange={(e) => setQ(e.target.value)} />}
        {files.value && !list.length && <Blank title="No files yet">Add one, then ask about it in Notes: the answer names the page it is from.</Blank>}
        {!!list.length && !shown.length && <Blank title="No file has that name" />}
        <ul className="tasks-rows" aria-label="Files">
          {shown.map((f) => (
            <li key={f.id} className={`task-row ${f.id === at?.file ? 'active' : ''}`}>
              <button type="button" className="task-row-main" aria-current={f.id === at?.file || undefined} onClick={() => setAt({ file: f.id, n: 1 })}>
                <span className="task-row-title">
                  <span className="ref-no">{f.ref}</span>
                  {f.name}
                </span>
                <span className="task-row-meta">
                  <span>{KINDS[f.kind] ?? f.kind}</span>
                  <How f={f} />
                  {f.hidden && <span className="note-hidden">hidden from AI</span>}
                  {!f.shared && <span className="note-hidden">only in a Slave chat</span>}
                </span>
              </button>
            </li>
          ))}
        </ul>
      </div>
      <div className="split-detail">
        {open && at ? (
          <FileView key={open.id} f={open} n={at.n} onPage={(n) => setAt({ file: open.id, n })} onBack={() => setAt(null)} />
        ) : at && files.value ? (
          <Blank title={`F${at.file} is not here any more`}>It was deleted.</Blank>
        ) : (
          <Blank title="Pick a file">You see each page beside what Conduit read from it.</Blank>
        )}
      </div>
    </div>
  );
}

/** Where a file stands, in a few words. */
function How({ f }: { f: Source }) {
  if (f.state === 'error') return <span className="text-warn">could not be read</span>;
  if (f.state === 'reading') return <span>reading{f.pages ? ` ${f.read} of ${f.pages}` : ''}…</span>;
  return (
    <span>
      {f.pages} {f.kind === 'pdf' ? (f.pages === 1 ? 'page' : 'pages') : f.pages === 1 ? 'part' : 'parts'}
    </span>
  );
}

function FileView({ f, n, onPage, onBack }: { f: Source; n: number; onPage: (n: number) => void; onBack: () => void }) {
  const of = useLoad(() => call<{ pages: SourcePage[] }>('GET', `/sources/${f.id}`), ['sources'], [f.id]);
  const pages = of.value?.pages ?? [];
  const at = Math.min(n, Math.max(pages.length, 1));
  const here = pages.find((p) => p.n === at);
  const page = useLoad(() => (here ? call<{ text: string }>('GET', `/sources/${f.id}/pages/${at}`) : Promise.resolve(null)), [], [f.id, at, !!here, f.addedAt, f.state]);
  const [error, setError] = useState('');
  const del = useArmedConfirm();
  const does = (p: Promise<unknown>, then?: () => void) =>
    void p.then(
      () => (setError(''), then?.()),
      (e: Error) => setError(e.message),
    );
  const looks = f.kind === 'pdf' || f.kind === 'picture';
  return (
    <div className="src-view">
      <div className="task-detail-top">
        <button type="button" className="btn-ghost btn-sm task-back" onClick={onBack}>
          ← Sources
        </button>
        <span className="ref-chip">{f.ref}</span>
        <span className="grow" />
        {f.state !== 'reading' && (
          <button type="button" className="btn-ghost btn-sm" title={f.kind === 'web' ? 'Get the page from the web again' : 'Read the file from its beginning again'} onClick={() => does(call('POST', `/sources/${f.id}/again`))}>
            {f.kind === 'web' ? 'Get it again' : 'Read again'}
          </button>
        )}
        <button type="button" className="btn-ghost btn-sm" title={f.kind === 'web' ? f.url : 'Opens in the app your Mac uses for such files'} onClick={() => does(call('POST', `/sources/${f.id}/open`))}>
          Open
        </button>
        <button
          type="button"
          className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`}
          title="Deletes the copy Conduit keeps. Your own file stays where it is"
          onBlur={del.disarm}
          onClick={() => (del.isArmed('d') ? does(call('DELETE', `/sources/${f.id}`), onBack) : del.arm('d'))}
        >
          {del.showsArmed('d') ? confirmLabel("delete Conduit's copy") : 'Delete'}
        </button>
      </div>
      <h2 className="src-name">{f.name}</h2>
      <div className="src-meta">
        <span>{KINDS[f.kind] ?? f.kind}</span>
        <span>{sizeOf(f.size)}</span>
        <How f={f} />
        <span title={new Date(f.addedAt).toLocaleString()}>added {when(f.addedAt)}</span>
        <label className="check m-0">
          <input type="checkbox" checked={!f.hidden} onChange={(e) => does(call('PATCH', `/sources/${f.id}`, { hidden: !e.target.checked }))} />
          Ask and your assistants may read it
        </label>
      </div>
      {f.kind === 'web' && <div className="hint m-0 src-url">{f.url}</div>}
      {!f.shared && (
        <div className="src-chat">
          <span>Given to a chat in Slave: only that chat has it, and it goes when the chat is deleted.</span>
          <button type="button" className="btn-secondary btn-sm" onClick={() => does(call('PATCH', `/sources/${f.id}`, { shared: true }))}>
            Add to knowledge
          </button>
        </div>
      )}
      <ErrorLine error={error || of.error || page.error} />
      {f.state === 'error' && (
        <div className="status bad" role="status">
          {f.error}
        </div>
      )}
      {!!pages.length && (
        <>
          <div className="src-pages">
            <button type="button" className="btn-secondary btn-sm" disabled={at <= 1} aria-label="Page before" onClick={() => onPage(at - 1)}>
              ←
            </button>
            <select aria-label="Page" value={at} onChange={(e) => onPage(Number(e.target.value))}>
              {pages.map((p) => (
                <option key={p.n} value={p.n}>
                  {p.label}
                </option>
              ))}
            </select>
            <button type="button" className="btn-secondary btn-sm" disabled={at >= pages.length} aria-label="Next page" onClick={() => onPage(at + 1)}>
              →
            </button>
          </div>
          <div className={looks ? 'src-both' : ''}>
            {looks && (
              <figure>
                <figcaption>The page</figcaption>
                <img key={`${f.id}/${at}`} src={`/api/ai-panel/sources/${f.id}/pages/${at}/picture`} alt={`${f.name}, ${here?.label ?? ''}`} />
              </figure>
            )}
            <section aria-label="What was read">
              <h3>
                What Conduit read
                {here?.seen && <span className="text-warn"> from a picture: check numbers against the page</span>}
              </h3>
              {page.value && (page.value.text.trim() ? <ReadText text={page.value.text} /> : <div className="hint m-0">There is no text on this page.</div>)}
            </section>
          </div>
        </>
      )}
      {f.state === 'reading' && !pages.length && (
        <div className="hint" role="status">
          Reading it…
        </div>
      )}
    </div>
  );
}

/** Text as it was read: rows of cells as a table, the rest as lines. */
export function ReadText({ text }: { text: string }) {
  const blocks: { table: boolean; lines: string[] }[] = [];
  for (const l of text.replace(/\n+$/, '').split('\n')) {
    const table = l.includes(' | ');
    const last = blocks.at(-1);
    if (last?.table === table) last.lines.push(l);
    else blocks.push({ table, lines: [l] });
  }
  return (
    <div className="src-text">
      {blocks.map((b, i) =>
        b.table ? (
          <div key={i} className="src-table">
            <table>
              <tbody>
                {b.lines.map((l, j) => (
                  <tr key={j}>
                    {l.split(' | ').map((c, k) => (
                      <td key={k}>{c}</td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <p key={i}>{b.lines.join('\n')}</p>
        ),
      )}
    </div>
  );
}
