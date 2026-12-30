import { Halves } from '../../components/Fold';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { CopyButton } from '../../components/AttemptLog';
import { Empty, PanelHead, SavedStart, Section } from '../../components/ui';
import { shownDiff } from './textDiff';
import { MASK } from '../../lib/share';
import { columnNames } from './columnNames';
import { RegisteredCommandPicker, SavedBar, loadJson, placeholders, useRegistered, useSavedSources } from '../../components/SavedSources';
import { plural } from '../../lib/text';

const LS_SOURCES = 'conduit.config.sources.v1';
const LS_FORM = 'conduit.config.form.v1';
/** Rows the compare table draws at first, and adds each time the reader scrolls to its end. */
const ROWS_STEP = 300;
const FORMATS = ['auto', 'env', 'properties', 'yaml', 'json', 'toml'] as const;

type Kind = 'file' | 'command';
type Format = (typeof FORMATS)[number];

interface Form {
  kind: Kind;
  path: string;
  command: string;
  params: Record<string, string>;
  format: Format;
}

interface Entry {
  key: string;
  value: string;
  secret: boolean;
  /** how many times the source sets this key, when more than once (the last one counts) */
  times?: number;
}

/** A source read into a column. */
interface Loaded {
  key: string;
  label: string;
  form: Form;
  format?: string;
  text?: string;
  /** the text with its secret values masked, by the server (it knows how each was written; a
   *  text it could not read is masked line by line); what every view shows until "Show secrets" */
  maskedText?: string;
  entries?: Entry[];
  error?: string;
  loading: boolean;
}

const BLANK: Form = { kind: 'file', path: '', command: '', params: {}, format: 'auto' };

export default function ConfigPanel() {
  const sources = useSavedSources<Form>(LS_SOURCES, BLANK);
  const { saved, setPicked, current } = sources;
  const [form, setForm] = useState<Form>(() => ({ ...BLANK, ...loadJson(LS_FORM, {}) }));
  const [loaded, setLoaded] = useState<Loaded[]>([]);
  const [view, setView] = useState<'compare' | 'diff' | 'text'>('compare');
  const [onlyDiff, setOnlyDiff] = useState(false);
  const [keyFilter, setKeyFilter] = useState('');
  const [reveal, setReveal] = useState(false);
  const [shown, setShown] = useState<Set<string>>(new Set());
  const [left, setLeft] = useState('');
  const [right, setRight] = useState('');
  const [textOf, setTextOf] = useState('');
  const [flashMsg, flash] = useFlash();
  const seq = useRef(0);
  /** each column's latest read: an answer to an older one (a Reload pressed twice, a source
   *  removed and added again while it was read) is dropped */
  const reads = useRef(new Map<string, number>());

  // a source's command runs once to its end: not one that changes things, nor one that streams
  const registered = useRegistered();
  const chosen = registered.find((c) => c.name === form.command);
  const params = chosen ? placeholders(chosen.command) : [];
  const missing = form.kind === 'command' ? params.filter((p) => !(form.params[p] ?? '').length) : [];
  const ready = form.kind === 'file' ? !!form.path.trim() : !!chosen && missing.length === 0;

  const set = <K extends keyof Form>(k: K, v: Form[K]) =>
    setForm((f) => {
      const next = { ...f, [k]: v };
      localStorage.setItem(LS_FORM, JSON.stringify(next));
      return next;
    });

  const read = async (key: string, f: Form) => {
    const n = (reads.current.get(key) ?? 0) + 1;
    reads.current.set(key, n);
    setLoaded((all) => all.map((l) => (l.key === key ? { ...l, loading: true, error: undefined } : l)));
    const r = await fetch('/api/config/read', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ source: f }),
    })
      .then((r) => r.json())
      .catch((e) => ({ ok: false, error: `Conduit's server did not answer (${e?.message ?? e})` }));
    if (reads.current.get(key) !== n) return;
    setLoaded((all) =>
      all.map((l) =>
        l.key === key
          ? // never the raw text in place of the masked one: a text the server sent no masked form of
            // shows only with "Show secrets"
            { ...l, loading: false, format: r.format, text: r.text, maskedText: r.maskedText, entries: r.ok ? r.entries : undefined, error: r.ok ? undefined : r.error }
          : l,
      ),
    );
  };

  const add = () => {
    if (!ready) return;
    const same = sources.same(current, form) && current;
    const label = same ? same.name : form.kind === 'file' ? form.path.trim().split('/').pop() || form.path : form.command;
    const key = same ? `s:${same.name}` : `u:${seq.current++}`;
    const f = { ...form, params: Object.fromEntries(params.map((p) => [p, form.params[p] ?? ''])) };
    setLoaded((all) => [...all.filter((l) => l.key !== key), { key, label, form: f, loading: true }]);
    if (!left) setLeft(key);
    else if (!right) setRight(key);
    if (!textOf) setTextOf(key);
    void read(key, f);
  };

  // a saved source added with one click: added once the form holds it
  const [addNext, setAddNext] = useState(0);
  useEffect(() => {
    if (addNext) add();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [addNext]);

  const remove = (key: string) => {
    // a read still under way is not let back in
    reads.current.set(key, (reads.current.get(key) ?? 0) + 1);
    setLoaded((all) => all.filter((l) => l.key !== key));
    // what was shown of it stays hidden if it is added again
    setShown((s) => new Set([...s].filter((k) => !k.startsWith(`${key}\u0000`))));
    if (left === key) setLeft('');
    if (right === key) setRight('');
    if (textOf === key) setTextOf(loaded.find((l) => l.key !== key)?.key ?? '');
  };

  const save = (name: string) => {
    sources.save(name, form);
    flash(`Saved "${name}"`);
  };

  // ---------- compare ----------

  const names = useMemo(() => columnNames(loaded), [loaded]);
  const nameOf = (l: Loaded) => names.get(l.key) ?? l.label;
  const columns = useMemo(() => loaded.filter((l) => l.entries), [loaded]);
  const table = useMemo(() => {
    const keys: string[] = [];
    const seen = new Set<string>();
    const byKey = columns.map((c) => new Map(c.entries!.map((e) => [e.key, e])));
    for (const c of columns)
      for (const e of c.entries!) if (!seen.has(e.key)) {
        seen.add(e.key);
        keys.push(e.key);
      }
    return keys.map((key) => {
      const cells = byKey.map((m) => m.get(key) ?? null);
      const present = cells.filter(Boolean) as Entry[];
      const differs = present.length !== cells.length || present.some((e) => e.value !== present[0].value);
      return { key, cells, differs, missing: present.length !== cells.length };
    });
  }, [columns]);
  const [drawn, setDrawn] = useState(ROWS_STEP);
  const end = useRef<HTMLDivElement>(null);
  const rows = table.filter((r) => (!onlyDiff || r.differs) && (!keyFilter || r.key.toLowerCase().includes(keyFilter.toLowerCase())));
  const differing = table.filter((r) => r.differs).length;
  // a new filter starts from the top again
  useEffect(() => setDrawn(ROWS_STEP), [onlyDiff, keyFilter, columns]);
  // more rows when the end of what is drawn scrolls into view
  useEffect(() => {
    const el = end.current;
    if (!el || drawn >= rows.length) return;
    const watch = new IntersectionObserver((seen) => seen.some((s) => s.isIntersecting) && setDrawn((d) => d + ROWS_STEP), { rootMargin: '400px' });
    watch.observe(el);
    return () => watch.disconnect();
  }, [drawn, rows.length, view]);

  const cellText = (col: string, e: Entry) => (e.secret && !reveal && !shown.has(`${col}\u0000${e.key}`) ? MASK : e.value);

  // ---------- text diff ----------

  const a = loaded.find((l) => l.key === left);
  const b = loaded.find((l) => l.key === right);
  const diff = useMemo(() => shownDiff(a, b, reveal), [a, b, reveal]);
  // the source picked for Text, else the first: one removed leaves the view on another, not blank
  const t = loaded.find((l) => l.key === textOf) ?? loaded[0];
  const tShown = t?.text == null ? undefined : reveal ? t.text : t.maskedText;

  return (
    <Halves>
      <div className="left">
        <PanelHead
          title="Config"
          tagline="Read settings from files (.env, .properties, YAML, JSON, TOML) or a registered command (kubectl get configmap -o yaml, vault kv get -format=json), and compare them key by key or line by line. Read only."
        />

        <SavedBar
          sources={sources}
          canSave={() => (ready ? null : form.kind === 'file' ? 'Write the file path first' : 'Pick a command first')}
          onSave={save}
          onOpen={(f) => setForm(f)}
          onMessage={flash}
          aiHint={(s) =>
            s.aiRead
              ? `The assistant may read "${s.name}" and compare it with other sources it may read; values that look like secrets are always masked for it, whatever you reveal here.`
              : 'The assistant cannot read this source.'
          }
        />
        {flashMsg && <div className="toast">{flashMsg}</div>}

        <Section title="Source">
          <div className="seg seg-sm" role="group" aria-label="Kind of source">
            {(
              [
                ['file', 'File', 'A settings file on this machine'],
                ['command', 'Command', "What a registered command prints (Commands panel)"],
              ] as const
            ).map(([id, label, title]) => (
              <button key={id} type="button" title={title} className={form.kind === id ? 'on' : ''} aria-pressed={form.kind === id} onClick={() => set('kind', id)}>
                {label}
              </button>
            ))}
          </div>
          {form.kind === 'file' ? (
            <>
              <label htmlFor="cfg-path">File</label>
              <input
                id="cfg-path"
                className="mono"
                value={form.path}
                spellCheck={false}
                placeholder="~/app/.env.production or /etc/app/config.yaml"
                onChange={(e) => set('path', e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && add()}
              />
            </>
          ) : (
            <>
              <RegisteredCommandPicker
                id="cfg"
                registered={registered}
                command={form.command}
                onCommand={(c) => set('command', c)}
                values={form.params}
                onValue={(p, v) => set('params', { ...form.params, [p]: v })}
                onEnter={add}
                example={
                  <>
                    Register it in the Commands panel first, for example <code>kubectl -n {'{{ns}}'} get configmap {'{{name}}'} -o yaml</code>.
                  </>
                }
              />
            </>
          )}
          <label htmlFor="cfg-format">Format</label>
          <select id="cfg-format" value={form.format} onChange={(e) => set('format', e.target.value as Format)}>
            {FORMATS.map((f) => (
              <option key={f} value={f}>
                {f === 'auto' ? 'Find out from the name or the text' : f}
              </option>
            ))}
          </select>
        </Section>

        <div className="action-bar">
          <button className="btn-primary" disabled={!ready} onClick={add}>
            Add to comparison
          </button>
          <span className="hint">{!ready ? (form.kind === 'file' ? 'Write the file path first.' : chosen ? `Fill in ${missing.join(', ')}.` : 'Pick a registered command first.') : 'Read it into a column on the right.'}</span>
        </div>

        {loaded.length > 0 && (
          <Section title="Read">
            {loaded.map((l) => (
              <div key={l.key} className="inline cfg-src">
                <span className="mono grow break">{nameOf(l)}</span>
                <span className="hint m-0">{l.loading ? 'reading…' : l.error ? 'failed' : `${plural(new Set(l.entries?.map((e) => e.key)).size, 'key')} · ${l.format}`}</span>
                <button className="btn-ghost btn-sm" onClick={() => void read(l.key, l.form)} title="Read it again">
                  Reload
                </button>
                <button className="btn-ghost btn-sm" onClick={() => remove(l.key)} aria-label={`Remove ${nameOf(l)}`}>
                  Remove
                </button>
              </div>
            ))}
          </Section>
        )}
      </div>

      <div className="right">
        {loaded.length === 0 && saved.length > 0 ? (
          <SavedStart
            title="Nothing to compare yet"
            what="sources"
            action="Add"
            items={saved.map((s) => ({ name: s.name, hint: s.kind === 'file' ? s.path : s.command }))}
            onOpen={(name) => {
              const s = saved.find((x) => x.name === name);
              if (!s) return;
              setPicked(name);
              setForm(sources.formOf(s));
              setAddNext((n) => n + 1);
            }}
          />
        ) : loaded.length === 0 ? (
          <Empty
            title="Nothing to compare yet"
            hint={
              <>
                Add two or more sources on the left, for example <code>~/app/.env.staging</code> and <code>~/app/.env.production</code>, then
                read them side by side: which keys one lacks, which values differ.
              </>
            }
          />
        ) : (
          <>
            <div className="inline">
              <div className="seg seg-sm" role="group" aria-label="View">
                {(
                  [
                    ['compare', 'Compare keys'],
                    ['diff', 'Text diff'],
                    ['text', 'Text'],
                  ] as const
                ).map(([id, label]) => (
                  <button key={id} type="button" className={view === id ? 'on' : ''} aria-pressed={view === id} onClick={() => setView(id)}>
                    {label}
                  </button>
                ))}
              </div>
              <span className="grow" />
              <label className="check" title="Show the values that look like secrets, everywhere on this page">
                <input type="checkbox" checked={reveal} onChange={(e) => setReveal(e.target.checked)} />
                Show secrets
              </label>
            </div>
            {loaded
              .filter((l) => l.error)
              .map((l) => (
                <div key={l.key} className="status bad mt-2">
                  <span role="status">
                    {nameOf(l)}: {l.error}
                  </span>
                </div>
              ))}

            {view === 'compare' && (
              <>
                <div className="logs-bar">
                  <input aria-label="Keys with" placeholder="Keys with…" value={keyFilter} spellCheck={false} onChange={(e) => setKeyFilter(e.target.value)} />
                  <label className="check">
                    <input type="checkbox" checked={onlyDiff} onChange={(e) => setOnlyDiff(e.target.checked)} />
                    Only differences
                  </label>
                  <span className="hint m-0">
                    {differing} of {plural(table.length, 'key')} {differing === 1 ? 'differs' : 'differ'}
                  </span>
                </div>
                <div className="cfg-table-wrap mt-2">
                  {/* fixed columns: the key's, then the same width for each source, so one long value
                      wraps in its own column instead of squeezing the others; narrower than that,
                      the table scrolls sideways */}
                  <table className="cfg-table" style={{ minWidth: `${20 + columns.length * 24}ch` }}>
                    <colgroup>
                      <col className="cfg-key-col" />
                      {columns.map((c) => (
                        <col key={c.key} />
                      ))}
                    </colgroup>
                    <thead>
                      <tr>
                        <th scope="col">Key</th>
                        {columns.map((c) => (
                          <th key={c.key} scope="col">
                            {nameOf(c)}
                          </th>
                        ))}
                      </tr>
                    </thead>
                    <tbody>
                      {rows.slice(0, drawn).map((r) => (
                        <tr key={r.key} className={r.differs ? 'cfg-differs' : undefined}>
                          <th scope="row" className="mono">
                            {r.key}
                          </th>
                          {r.cells.map((e, i) => {
                            const col = columns[i].key;
                            if (!e)
                              return (
                                <td key={col} className="cfg-missing">
                                  missing
                                </td>
                              );
                            const masked = cellText(col, e) === MASK;
                            return (
                              <td key={col} className={`mono ${e.secret ? 'cfg-secret' : ''}`}>
                                {e.secret ? (
                                  <button
                                    type="button"
                                    className="cfg-reveal"
                                    aria-label={`${masked ? 'Show' : 'Hide'} ${r.key} in ${nameOf(columns[i])}`}
                                    title={masked ? 'Looks like a secret: show it' : 'Hide it'}
                                    onClick={() =>
                                      setShown((s) => {
                                        const k = `${col}\u0000${e.key}`;
                                        const next = new Set(s);
                                        if (next.has(k)) next.delete(k);
                                        else next.add(k);
                                        return next;
                                      })
                                    }
                                  >
                                    {cellText(col, e)}
                                  </button>
                                ) : (
                                  e.value || <span className="faint">(empty)</span>
                                )}
                                {e.times && (
                                  <span className="cfg-dup" title={`${r.key} is set ${e.times} times in this source; the last one counts`}>
                                    {' '}
                                    (defined {e.times}×)
                                  </span>
                                )}
                              </td>
                            );
                          })}
                        </tr>
                      ))}
                    </tbody>
                  </table>
                  {rows.length === 0 && <div className="hint">{table.length ? 'No key matches.' : 'No keys read yet.'}</div>}
                  {drawn < rows.length && (
                    <div ref={end} className="hint cfg-more">
                      {plural(rows.length - drawn, 'more key', 'more keys')}: they appear as you scroll.
                    </div>
                  )}
                </div>
              </>
            )}

            {view === 'diff' && (
              <>
                <div className="logs-bar">
                  <select aria-label="Left side" value={left} onChange={(e) => setLeft(e.target.value)}>
                    <option value="">Pick a source…</option>
                    {loaded.map((l) => (
                      <option key={l.key} value={l.key}>
                        {nameOf(l)}
                      </option>
                    ))}
                  </select>
                  <span className="hint m-0">against</span>
                  <select aria-label="Right side" value={right} onChange={(e) => setRight(e.target.value)}>
                    <option value="">Pick a source…</option>
                    {loaded.map((l) => (
                      <option key={l.key} value={l.key}>
                        {nameOf(l)}
                      </option>
                    ))}
                  </select>
                  {Array.isArray(diff) && (
                    <span className="hint m-0">
                      {diff.filter((l) => l.op === '-').length} removed · {diff.filter((l) => l.op === '+').length} added
                    </span>
                  )}
                </div>
                {diff === null ? (
                  <div className="hint">These two differ in too many lines to diff line by line: compare their keys, or read each as text.</div>
                ) : diff === 'unmasked' ? (
                  <div className="hint">One of these texts could not be masked, so their diff shows only with Show secrets ticked.</div>
                ) : diff ? (
                  <pre className="cmd-out cfg-diff mt-2" aria-label="Line differences">
                    {diff.map((l, i) => (
                      <div
                        key={i}
                        className={l.op === '-' ? 'cfg-del' : l.op === '+' ? 'cfg-add' : undefined}
                        title={l.hidden ? 'A masked value differs on this line: tick Show secrets to see it' : undefined}
                      >
                        <span className="cfg-ln">{l.a ?? ''}</span>
                        <span className="cfg-ln">{l.b ?? ''}</span>
                        <span className="cfg-op">{l.op}</span>
                        <span className="cfg-text">
                          {l.text || ' '}
                          {l.hidden && <span className="cfg-hidden-change">masked value differs</span>}
                        </span>
                      </div>
                    ))}
                  </pre>
                ) : (
                  <div className="hint">Pick two sources that were read.</div>
                )}
              </>
            )}

            {view === 'text' && (
              <>
                <div className="logs-bar">
                  <select aria-label="Source" value={t?.key ?? ''} onChange={(e) => setTextOf(e.target.value)}>
                    {loaded.map((l) => (
                      <option key={l.key} value={l.key}>
                        {nameOf(l)}
                      </option>
                    ))}
                  </select>
                  {tShown != null && (
                    // what is shown is what is copied: masked unless "Show secrets" is ticked
                    <CopyButton text={tShown} label="Copy text" title={reveal ? 'The text as read, secrets included' : 'The text as shown, secrets masked (tick Show secrets to copy them)'} />
                  )}
                </div>
                {t?.text != null &&
                  (tShown != null ? (
                    <pre className="cmd-out mt-2">{tShown}</pre>
                  ) : (
                    <div className="hint">This text could not be masked, so it shows only with Show secrets ticked.</div>
                  ))}
              </>
            )}
          </>
        )}
      </div>
    </Halves>
  );
}
