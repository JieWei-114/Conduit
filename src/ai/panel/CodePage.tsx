import { useEffect, useRef, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { callCode, type CodeDef, type CodeFolder } from './api';
import { PageTitle, Blank, ErrorLine, useLoad } from './ui';

/** The user's code as a map: what is defined where, what uses it, what it uses. Made on this Mac
 *  from the folders added here, with no AI. */
export default function CodePage() {
  const folders = useLoad(() => callCode<CodeFolder[]>('GET', ''), ['rules']);
  const [picked, setPicked] = useState('');
  const [adding, setAdding] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const list = folders.value ?? [];
  const open = list.find((f) => f.path === picked) ?? list[0];
  const del = useArmedConfirm();
  const does = (p: Promise<unknown>) =>
    p.then(
      () => (setError(''), folders.reload()),
      (e: Error) => setError(e.message),
    );
  const add = async () => {
    setBusy(true);
    try {
      setPicked(await callCode<string>('POST', '', { path: adding }));
      setAdding('');
      setError('');
      await folders.reload();
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy(false);
  };

  return (
    <div className="code-page">
        <PageTitle>Code</PageTitle>
      <form
        className="ask-bar"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <input aria-label="A folder of code" placeholder="A folder of code: ~/projects/my-app" value={adding} spellCheck={false} onChange={(e) => setAdding(e.target.value)} />
        <button className="btn-secondary" disabled={!adding.trim() || busy}>
          {busy ? 'Reading…' : 'Add'}
        </button>
      </form>
      <div className="hint m-0">Read on this Mac, without AI. An assistant connected to Conduit can look things up in these folders; what it looks up goes to the company that runs it. Add only code it may see.</div>
      <ErrorLine error={error || folders.error} />
      {folders.value && !list.length && <Blank title="No code yet">Add a project, then find a function by its name or by what it does, and see everything that uses it.</Blank>}
      {open && (
        <>
          <div className="code-folder">
            {list.length > 1 ? (
              <select aria-label="Folder" value={open.path} onChange={(e) => setPicked(e.target.value)}>
                {list.map((f) => (
                  <option key={f.path} value={f.path}>
                    {f.name}
                  </option>
                ))}
              </select>
            ) : (
              <b>{open.name}</b>
            )}
            <span className="hint m-0" title={open.path}>
              {open.files.toLocaleString()} files, {open.lines.toLocaleString()} lines, {open.definitions.toLocaleString()} definitions{open.cut ? ' (it has more files than are read)' : ''}
            </span>
            <span className="grow" />
            <button
              type="button"
              className={`btn-ghost btn-sm ${del.showsArmed('d') ? 'btn-on' : ''}`}
              title="Takes it off this page. The folder itself is not touched"
              onBlur={del.disarm}
              onClick={() => (del.isArmed('d') ? void does(callCode('DELETE', `?path=${encodeURIComponent(open.path)}`)) : del.arm('d'))}
            >
              {del.showsArmed('d') ? confirmLabel('take it off') : 'Take off'}
            </button>
          </div>
          <ErrorLine error={open.error ?? ''} />
          {!open.error && <Finder key={open.path} folder={open.path} />}
        </>
      )}
    </div>
  );
}

function Finder({ folder }: { folder: string }) {
  const [q, setQ] = useState('');
  const [asked, setAsked] = useState('');
  useEffect(() => {
    const t = setTimeout(() => setAsked(q.trim()), 250);
    return () => clearTimeout(t);
  }, [q]);
  // the way here, to go back along
  const [trail, setTrail] = useState<string[]>([]);
  const at = trail.at(-1);
  const found = useLoad(() => (asked ? callCode<{ found: CodeDef[] }>('POST', '/find', { path: folder, q: asked }) : Promise.resolve(null)), [], [asked]);
  const map = useLoad(() => callCode<{ map: string }>('POST', '/map', { path: folder }), [], [folder]);
  const one = useLoad(() => (at ? callCode<{ found: CodeDef[] }>('POST', '/find', { path: folder, q: at }) : Promise.resolve(null)), [], [at]);
  const top = useRef<HTMLDivElement>(null);
  const go = (place: string) => {
    setTrail((t) => [...t, place]);
    top.current?.scrollIntoView({ block: 'nearest' });
  };
  const shown = at ? one.value?.found[0] : undefined;
  return (
    <div className="code-find" ref={top}>
      <input
        aria-label="Find in the code"
        placeholder="Find by name, or by what it does: parse a cron expression"
        value={q}
        spellCheck={false}
        onChange={(e) => {
          setQ(e.target.value);
          setTrail([]);
        }}
      />
      <ErrorLine error={found.error || map.error || one.error} />
      {at ? (
        <>
          <div>
            <button type="button" className="btn-ghost btn-sm" onClick={() => setTrail((t) => t.slice(0, -1))}>
              ← {trail.length > 1 ? 'Back' : asked ? 'Results' : 'Map'}
            </button>
          </div>
          {shown && <Whole d={shown} onOpen={go} />}
        </>
      ) : asked ? (
        found.value && !found.value.found.length ? (
          <Blank title="Nothing like it">Try other words, or a part of its name.</Blank>
        ) : (
          <ul className="code-list" aria-label="Found">
            {found.value?.found.map((d) => (
              <li key={d.at}>
                <button type="button" onClick={() => go(d.at)}>
                  <Head d={d} />
                </button>
              </li>
            ))}
          </ul>
        )
      ) : (
        map.value && <Overview map={map.value.map} onOpen={go} />
      )}
    </div>
  );
}

function Head({ d }: { d: CodeDef }) {
  return (
    <>
      <span className="code-name">
        <b>{d.name}</b> <span>{d.kind}</span>
        {d.test && <span>in a test</span>}
      </span>
      <span className="code-at">{d.at}</span>
      {d.doc && <span className="code-doc">{d.doc}</span>}
    </>
  );
}

function Whole({ d, onOpen }: { d: CodeDef; onOpen: (place: string) => void }) {
  const side = (title: string, all: CodeDef['uses'], none: string, more = 0) => (
    <section>
      <h3>{title}</h3>
      {all?.length ? (
        <ul className="code-links">
          {all.map((u) => (
            <li key={`${u.name} ${u.at}`}>
              <button type="button" title={`Open ${u.name}`} onClick={() => onOpen(u.at)}>
                <b>{u.name}</b>
                <span className="code-at">
                  {u.at}
                  {u.test ? ' (test)' : ''}
                </span>
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <div className="hint m-0">{none}</div>
      )}
      {more > 0 && <div className="hint m-0">and {more} more</div>}
    </section>
  );
  return (
    <article className="code-whole" aria-label={d.name}>
      <Head d={d} />
      <pre>{d.head}</pre>
      <div className="code-sides">
        {side('Used by', d.usedBy, 'Nothing found by name: it may be called through a trait or an interface, or from outside.', (d.usedByAll ?? 0) - (d.usedBy?.length ?? 0))}
        {side('Uses', d.uses, 'Nothing else of this code.')}
      </div>
    </article>
  );
}

/** What the rest leans on: each file with its main definitions. */
function Overview({ map, onOpen }: { map: string; onOpen: (place: string) => void }) {
  const files: { path: string; lines: string; defs: { line: string; head: string }[] }[] = [];
  for (const l of map.split('\n')) {
    const def = /^ {2}(\d+): (.*)$/.exec(l);
    const file = /^(.+) \((\d+) lines\)$/.exec(l);
    if (def) files.at(-1)?.defs.push({ line: def[1], head: def[2] });
    else if (file) files.push({ path: file[1], lines: file[2], defs: [] });
  }
  return (
    <section aria-label="What the code leans on">
      <h3>What the rest leans on most</h3>
      <div className="code-files">
        {files.map((f) => (
          <div key={f.path} className="code-file">
            <span className="code-at">
              {f.path}, {Number(f.lines).toLocaleString()} lines
            </span>
            {f.defs.map((d) => (
              <button key={d.line} type="button" onClick={() => onOpen(`${f.path}:${d.line}`)}>
                {d.head}
              </button>
            ))}
          </div>
        ))}
      </div>
    </section>
  );
}
