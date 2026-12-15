import { useEffect, useMemo, useRef, useState } from 'react';
import { SaveAs } from '../../components/SaveAs';
import { useFlash } from '../../hooks/useFlash';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { plural } from '../../lib/text';
import { CopyButton } from '../../components/AttemptLog';
import { SecretField } from '../../components/SecretField';
import { looksProd } from '../../components/KubeTarget';
import { isSensitiveHeader, MASK } from '../../lib/share';
import { AiReadToggle, Empty, PanelHead, Section } from '../../components/ui';
import rules from './command-rules.json';
import { stripAnsi, writesThings } from './commandRules';
import { StreamSource } from '../../lib/streams';

const LS_SAVED = 'conduit.commands.v1';
const LS_FORM = 'conduit.commands.form.v1';
/** Parameter values by command (its saved name; '' for one not saved), then by parameter. */
const LS_PARAMS = 'conduit.commands.params.v2';
/** Before: one set of values shared by every command, by parameter name. */
const LS_PARAMS_OLD = 'conduit.commands.params.v1';
/** Lines a streamed command keeps on screen; older ones drop off the top. */
const STREAM_LINES_MAX = 5000;
const RUN_KEY = navigator.platform.startsWith('Mac') ? '⌘↵' : 'Ctrl+↵';

type Mode = 'once' | 'stream';

interface Form {
  description: string;
  command: string;
  cwd: string;
  mode: Mode;
  timeoutSecs: string;
  /** asks a second time before running: it deploys, deletes, writes */
  changes: boolean;
}

interface Saved extends Form {
  name: string;
  /** the AI assistant may run it on its own (only one that runs once and changes nothing) */
  aiRun?: boolean;
  /** the user checked that it only reads, though it looks like it changes things */
  readsOnly?: boolean;
  /** the parameters the assistant may give a local file or folder in */
  pathParams?: string[];
}

const BLANK: Form = { description: '', command: '', cwd: '', mode: 'once', timeoutSecs: '60', changes: false };

function load<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}

/** The `{{name}}` placeholders in `command`, in order, each once: the same rule as the server's. */
function placeholders(command: string): string[] {
  const out: string[] = [];
  for (const m of command.matchAll(/\{\{[ \t]*([A-Za-z0-9_.-]+)[ \t]*\}\}/g)) if (!out.includes(m[1])) out.push(m[1]);
  return out;
}

/** Whether `command` can run a value as code or as a command: the rules the server holds the
 *  assistant to (`commands::evaluates`), from the same file. */
const RUNS_VALUES = new RegExp(rules.rules.join('|'), 'i');
function runsValues(command: string): boolean {
  // quotes and backslashes change nothing about what a tool does with its arguments
  return placeholders(command).length > 0 && RUNS_VALUES.test(command.replace(/["'\\]/g, ''));
}

/** The values kept before they were kept by command: each saved command takes those of its own
 *  parameters, the unsaved one all of them. */
function loadValues(saved: Saved[]): Record<string, Record<string, string>> {
  const now = load<Record<string, Record<string, string>> | null>(LS_PARAMS, null);
  if (now) return now;
  const old = load<Record<string, string>>(LS_PARAMS_OLD, {});
  const out: Record<string, Record<string, string>> = { '': old };
  for (const c of saved) out[c.name] = Object.fromEntries(placeholders(c.command).filter((p) => p in old).map((p) => [p, old[p]]));
  try {
    localStorage.removeItem(LS_PARAMS_OLD);
  } catch {
    /* kept in memory only */
  }
  return out;
}

const fmtTime = (ms: number) => new Date(ms).toLocaleTimeString(undefined, { hour12: false }) + '.' + String(ms % 1000).padStart(3, '0');

/** Conduit's server answers JSON; anything else becomes an error that says what came back. */
async function call(path: string, body: unknown, signal?: AbortSignal): Promise<any> {
  try {
    const r = await fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body), signal });
    const text = await r.text();
    try {
      return JSON.parse(text);
    } catch {
      return { ok: false, error: text.trim() || `the server answered ${r.status}` };
    }
  } catch (e) {
    if ((e as Error)?.name === 'AbortError') return { ok: false, error: 'Stopped' };
    return { ok: false, error: `Conduit's server did not answer (${(e as Error)?.message ?? e})` };
  }
}

interface Line {
  n: number;
  err: boolean;
  text: string;
  /** when it arrived */
  at: number;
}

type Result =
  | { kind: 'once'; ok: boolean; exitCode?: number | null; stdout?: string; stderr?: string; truncated?: boolean; error?: string; durationMs?: number }
  | {
      kind: 'stream';
      lines: Line[];
      dropped: number;
      running: boolean;
      /** started, and its shell's environment still being read (the first run reads the login shell) */
      starting?: boolean;
      exitCode?: number | null;
      error?: string;
      durationMs?: number;
    };
type Streamed = Extract<Result, { kind: 'stream' }>;

export default function CommandsPanel() {
  const [saved, setSaved] = useState<Saved[]>(() => load(LS_SAVED, []));
  const [picked, setPicked] = useState('');
  const [form, setForm] = useState<Form>(() => ({ ...BLANK, ...load(LS_FORM, {}) }));
  const [allValues, setAllValues] = useState<Record<string, Record<string, string>>>(() => loadValues(load(LS_SAVED, [])));
  /** a name taken, offered once more before it is replaced */
  const [replacing, setReplacing] = useState('');
  /** where the working folder is, or why it cannot be, once the field is left */
  const [folder, setFolder] = useState<{ ok: boolean; text: string } | null>(null);
  const [filter, setFilter] = useState('');
  const [wrap, setWrap] = useState(true);
  const [times, setTimes] = useState(false);
  const [atEnd, setAtEnd] = useState(true);
  const [result, setResult] = useState<Result | null>(null);
  /** what is running: its mode decides how Stop ends it */
  const [running, setRunning] = useState<Mode | null>(null);
  const [flashMsg, flash] = useFlash();
  const confirm = useArmedConfirm();
  const source = useRef<StreamSource | null>(null);
  const abort = useRef<AbortController | null>(null);
  const outRef = useRef<HTMLPreElement>(null);
  /** whether the stream view follows the newest line: off once the reader scrolls up */
  const following = useRef(true);
  /** lines received and not yet on screen: added once per frame, so fast output stays smooth */
  const pending = useRef<Line[]>([]);
  const frame = useRef(0);
  const seq = useRef(0);

  useEffect(() => localStorage.setItem(LS_FORM, JSON.stringify(form)), [form]);
  useEffect(() => localStorage.setItem(LS_PARAMS, JSON.stringify(allValues)), [allValues]);
  // each command keeps its own values: a token given to one does not fill another's field
  const values = allValues[picked] ?? {};
  const setValue = (p: string, v: string) => setAllValues((all) => ({ ...all, [picked]: { ...(all[picked] ?? {}), [p]: v } }));
  useEffect(
    () => () => {
      source.current?.close();
      abort.current?.abort();
      cancelAnimationFrame(frame.current);
    },
    [],
  );

  const set = <K extends keyof Form>(k: K, v: Form[K]) => setForm((f) => ({ ...f, [k]: v }));
  const persist = (next: Saved[]) => {
    setSaved(next);
    localStorage.setItem(LS_SAVED, JSON.stringify(next));
  };
  const params = placeholders(form.command);
  const evaluates = runsValues(form.command);
  const missing = params.filter((p) => !(values[p] ?? '').length);
  const current = saved.find((s) => s.name === picked);
  const busy = running !== null;
  const timeout = Number(form.timeoutSecs.trim());
  const timeoutBad = form.mode === 'once' && !(Number.isInteger(timeout) && timeout >= 1 && timeout <= 3600);
  const writes = writesThings(form.command);

  const spec = () => ({
    command: form.command,
    cwd: form.cwd.trim() || undefined,
    timeoutSecs: timeoutBad ? 60 : timeout,
    params: Object.fromEntries(params.map((p) => [p, values[p] ?? ''])),
  });

  const runOnce = async () => {
    const ctl = new AbortController();
    abort.current = ctl;
    setRunning('once');
    setResult(null);
    const r = await call('/api/commands/run', spec(), ctl.signal);
    // stopped, and maybe another run started since: this answer is no longer the one shown
    if (abort.current !== ctl) return;
    abort.current = null;
    setResult({ kind: 'once', ...r });
    setRunning(null);
  };

  const flushLines = () => {
    frame.current = 0;
    const add = pending.current;
    pending.current = [];
    setResult((r) => {
      if (r?.kind !== 'stream') return r;
      const lines = r.lines.concat(add);
      const over = Math.max(0, lines.length - STREAM_LINES_MAX);
      return { ...r, lines: over ? lines.slice(over) : lines, dropped: r.dropped + over };
    });
  };

  const runStream = async () => {
    setRunning('stream');
    following.current = true;
    setAtEnd(true);
    pending.current = [];
    setResult({ kind: 'stream', lines: [], dropped: 0, running: true, starting: true });
    const update = (fn: (r: Streamed) => Partial<Streamed>) => setResult((r) => (r?.kind === 'stream' ? { ...r, ...fn(r) } : r));
    // registered first, then connected to: a command never starts from a plain GET
    const started = await call('/api/commands/start', spec());
    if (!started.ok) {
      update(() => ({ running: false, error: started.error }));
      setRunning(null);
      return;
    }
    const es = new StreamSource(`/api/commands/stream?id=${encodeURIComponent(started.id)}`);
    source.current = es;
    const end = (fields: Partial<Streamed>) => {
      es.close();
      if (source.current === es) source.current = null;
      cancelAnimationFrame(frame.current);
      flushLines();
      update(() => ({ running: false, ...fields }));
      setRunning(null);
    };
    es.addEventListener('ready', () => update(() => ({ starting: false })));
    es.addEventListener('line', (e) => {
      const d = JSON.parse((e as MessageEvent).data);
      pending.current.push({ n: seq.current++, err: d.stream === 'err', text: stripAnsi(d.text), at: Date.now() });
      if (!frame.current) frame.current = requestAnimationFrame(flushLines);
    });
    es.addEventListener('exit', (e) => {
      const d = JSON.parse((e as MessageEvent).data);
      end({ exitCode: d.exitCode, durationMs: d.durationMs, starting: false });
    });
    es.addEventListener('error', (e) => {
      let error = "the stream from Conduit's server closed";
      try {
        const data = (e as MessageEvent).data;
        if (data) error = JSON.parse(data).error ?? error;
      } catch {
        /* the stream itself failed */
      }
      end({ error, starting: false });
    });
  };

  /** End what is running: closing the stream or the request ends the command and its group. */
  const stop = () => {
    if (source.current) {
      source.current.close();
      source.current = null;
      cancelAnimationFrame(frame.current);
      flushLines();
      setResult((r) => (r?.kind === 'stream' ? { ...r, running: false, starting: false, error: 'Stopped' } : r));
    }
    if (abort.current) {
      abort.current.abort();
      abort.current = null;
      // said here: the aborted request's own answer comes later and is dropped
      setResult({ kind: 'once', ok: false, error: 'Stopped' });
    }
    setRunning(null);
  };

  const canRun = !!form.command.trim() && missing.length === 0 && !busy && !timeoutBad;
  const run = () => {
    if (!canRun) return;
    if (form.changes && !confirm.isArmed('run')) return confirm.arm('run');
    confirm.disarm();
    if (form.mode === 'stream') void runStream();
    else void runOnce();
  };

  // follow the newest line unless the reader scrolled up
  useEffect(() => {
    const el = outRef.current;
    if (el && following.current) el.scrollTop = el.scrollHeight;
  }, [result, filter]);

  const save = (name: string) => {
    if (name !== picked && name !== replacing && saved.some((s) => s.name === name)) {
      setReplacing(name);
      return { keepOpen: `"${name}" already exists. Press Save again to replace it.` };
    }
    const old = saved.find((s) => s.name === name);
    // saved again unchanged, it keeps "AI can run" and what was said of it; a changed command
    // starts unticked
    const same = old && old.command === form.command && old.cwd === form.cwd && old.mode === form.mode;
    const keep = same && !form.changes && form.mode === 'once';
    const aiRun = keep ? old.aiRun : undefined;
    const readsOnly = keep ? old.readsOnly : undefined;
    const pathParams = keep ? old.pathParams : undefined;
    persist([...saved.filter((s) => s.name !== name), { name, ...form, aiRun, readsOnly, pathParams }].sort((a, b) => a.name.localeCompare(b.name)));
    // the values typed go with it
    setAllValues((all) => ({ ...all, [name]: { ...(all[name] ?? {}), ...values } }));
    setPicked(name);
    setReplacing('');
    return `Saved "${name}"`;
  };

  const outputText =
    result?.kind === 'once'
      ? stripAnsi([result.stdout, result.stderr].filter(Boolean).join('\n'))
      : result?.kind === 'stream'
        ? result.lines.map((l) => l.text).join('\n')
        : '';
  const shownLines = useMemo(() => {
    if (result?.kind !== 'stream') return [];
    const f = filter.trim().toLowerCase();
    return f ? result.lines.filter((l) => l.text.toLowerCase().includes(f)) : result.lines;
  }, [result, filter]);
  const currentWrites = current ? writesThings(current.command) : null;
  const aiBlocked = !!current && (current.changes || current.mode !== 'once' || runsValues(current.command) || (!!currentWrites && !current.readsOnly));
  const setSaved1 = (patch: Partial<Saved>) => current && persist(saved.map((s) => (s.name === current.name ? { ...s, ...patch } : s)));
  // the command as it will run, values in place (secret-looking ones hidden): what Run asks about
  const preview = form.command.replace(/\{\{[ \t]*([A-Za-z0-9_.-]+)[ \t]*\}\}/g, (_, p: string) => {
    const v = values[p] ?? '';
    return v ? (isSensitiveHeader(p) ? MASK : v) : `{{${p}}}`;
  });
  const prod = looksProd(preview) || looksProd(form.cwd);
  const checkFolder = async () => {
    const r = await call('/api/commands/folder', { cwd: form.cwd });
    setFolder(r.ok ? { ok: true, text: r.path } : { ok: false, text: r.error ?? 'it cannot be used' });
  };

  return (
    <div className="layout">
      <div className="left">
        <PanelHead
          title="Commands"
          tagline="Save the shell commands you run often, with {{parameters}}, and run them here, on this machine, with your shell's PATH."
        />

        <div className="saved-bar">
          <select
            value={picked}
            aria-label="Saved commands"
            onChange={(e) => {
              // a different command: what was running for the last one ends
              if (busy) stop();
              setPicked(e.target.value);
              setReplacing('');
              setFolder(null);
              const s = saved.find((x) => x.name === e.target.value);
              if (s) {
                const { name: _n, aiRun: _a, readsOnly: _r, pathParams: _p, ...f } = s;
                setForm({ ...BLANK, ...f });
              }
              setResult(null);
            }}
          >
            <option value="">{saved.length ? 'Open a saved command…' : 'No saved commands yet'}</option>
            {saved.map((s) => (
              <option key={s.name} value={s.name}>
                {s.name}
                {s.aiRun ? ' (AI can run)' : ''}
              </option>
            ))}
          </select>
          <SaveAs suggested={picked} canSave={() => (form.command.trim() ? null : 'Write the command first')} onSave={save} onMessage={flash} />
          <button
            className={`btn-secondary btn-danger ${confirm.showsArmed('delete') ? 'btn-on' : ''}`}
            disabled={!picked}
            title="Delete the selected saved command"
            onClick={() => {
              if (!confirm.isArmed('delete')) return confirm.arm('delete');
              confirm.disarm();
              persist(saved.filter((s) => s.name !== picked));
              setAllValues(({ [picked]: _gone, ...rest }) => rest);
              setPicked('');
              void (window as unknown as { __conduitFlush?: () => Promise<void> }).__conduitFlush?.();
            }}
            onBlur={confirm.disarm}
            onMouseLeave={confirm.disarm}
          >
            {confirm.showsArmed('delete') ? confirmLabel('delete') : 'Delete'}
          </button>
        </div>
        {current && (
          <AiReadToggle
            name={current.name}
            label="AI can run"
            checked={!!current.aiRun && !aiBlocked}
            disabled={aiBlocked}
            onChange={(on) => setSaved1({ aiRun: on })}
            hint={
              aiBlocked
                ? currentWrites && !current.changes && current.mode === 'once' && !runsValues(current.command)
                  ? `It looks like it changes things (${currentWrites}): the assistant can only tell you to run it, unless you say below that it only reads.`
                  : 'Not for a command that changes things, streams, or can run a value as code: the assistant can only tell you to run it.'
                : current.aiRun
                  ? `The assistant may run "${current.name}" with plain values it picks; a value that names a local file or folder is refused unless you allow a path below. What it prints goes to its provider, well-known tokens masked. Mark only commands that read.`
                  : 'The assistant can only tell you to run it.'
            }
          />
        )}
        {current && currentWrites && !current.changes && current.mode === 'once' && !runsValues(current.command) && (
          <label className="check ai-read-extra" title="Conduit goes by the command's words; you know what it does">
            <input type="checkbox" checked={!!current.readsOnly} onChange={(e) => setSaved1({ readsOnly: e.target.checked, aiRun: e.target.checked ? current.aiRun : false })} />
            It only reads, though it looks like it changes things ({currentWrites})
          </label>
        )}
        {current?.aiRun && !aiBlocked && placeholders(current.command).length > 0 && (
          <div className="ai-read-extra">
            <span className="hint m-0">AI may give a path in:</span>
            {placeholders(current.command).map((p) => (
              <label key={p} className="check mono" title={`Let the assistant pass a local file or folder as {{${p}}}: what the command then prints of it goes to its provider`}>
                <input
                  type="checkbox"
                  checked={!!current.pathParams?.includes(p)}
                  onChange={(e) => setSaved1({ pathParams: e.target.checked ? [...(current.pathParams ?? []), p] : (current.pathParams ?? []).filter((x) => x !== p) })}
                />
                {p}
              </label>
            ))}
          </div>
        )}
        {flashMsg && <div className="toast">{flashMsg}</div>}

        <Section title="Command" hint="Shell syntax works: pipes, &&, variables. Write {{name}} where a value goes, outside single quotes.">
          <textarea
            rows={5}
            className="mono"
            value={form.command}
            spellCheck={false}
            aria-label="Command"
            placeholder="kubectl -n {{namespace}} logs deploy/{{app}} --tail 200"
            onChange={(e) => set('command', e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) run();
            }}
          />
          {writes && !form.changes && (
            <div className="hint text-warn">
              It looks like it changes things (<code>{writes}</code>): tick <b>Changes things</b> below so Run asks first.
            </div>
          )}
          <label htmlFor="cmd-desc">Description</label>
          <input
            id="cmd-desc"
            className="text"
            value={form.description}
            placeholder="What it does, in one line (the AI assistant sees this, not the command)"
            onChange={(e) => set('description', e.target.value)}
          />
          <div className="row mt-2">
            <div>
              <label className="field-first" htmlFor="cmd-cwd">
                Working folder
              </label>
              <input
                id="cmd-cwd"
                value={form.cwd}
                spellCheck={false}
                placeholder="~ (home); ~/… works"
                onChange={(e) => {
                  set('cwd', e.target.value);
                  setFolder(null);
                }}
                onBlur={() => void checkFolder()}
              />
            </div>
            {form.mode === 'once' && (
              <div className="w-sm">
                <label className="field-first" htmlFor="cmd-timeout">
                  Stop after (s)
                </label>
                <input
                  id="cmd-timeout"
                  inputMode="numeric"
                  value={form.timeoutSecs}
                  aria-invalid={timeoutBad}
                  aria-describedby={timeoutBad ? 'cmd-timeout-bad' : undefined}
                  onChange={(e) => set('timeoutSecs', e.target.value)}
                />
              </div>
            )}
          </div>
          {folder && <div className={`hint ${folder.ok ? 'faint mono cell-wrap' : 'text-bad'}`}>{folder.ok ? `Runs in ${folder.text}` : folder.text}</div>}
          {timeoutBad && (
            <div id="cmd-timeout-bad" className="hint text-bad">
              Stop after: a whole number of seconds from 1 to 3600.
            </div>
          )}
          <div className="inline mt-3">
            <div className="seg seg-sm" role="group" aria-label="How it runs">
              {(
                [
                  ['once', 'Run once', 'Wait for it to end, then show its output'],
                  ['stream', 'Stream lines', 'Show each line as it is printed, until it ends or you stop it'],
                ] as const
              ).map(([id, label, title]) => (
                <button
                  key={id}
                  type="button"
                  title={title}
                  disabled={busy}
                  className={form.mode === id ? 'on' : ''}
                  aria-pressed={form.mode === id}
                  onClick={() => set('mode', id)}
                >
                  {label}
                </button>
              ))}
            </div>
            <label className="check">
              <input type="checkbox" checked={form.changes} onChange={(e) => set('changes', e.target.checked)} />
              Changes things (ask before running)
            </label>
          </div>
        </Section>

        <Section
          title="Parameters"
          hint={
            params.length
              ? 'Each value is one argument, never read as shell code. A value starting with - can still be read as an option: put -- before it in the command where the tool allows.'
              : undefined
          }
        >
          {evaluates && (
            <div className="hint text-warn m-0">
              This command can run a value as code or as a command (eval, sh -c, ssh, [[ ]], python -c, a value where
              a command's name goes, …): only put values you trust in it. The assistant may not run it. A placeholder
              inside (( )), $[ ], ${'{…}'} or backticks is refused.
            </div>
          )}
          {params.length === 0 ? (
            <div className="hint m-0">None. Write {'{{name}}'} in the command to add one.</div>
          ) : (
            params.map((p) => (
              <div key={p} className="row mt-2">
                <label className="w-md m-0 mono" htmlFor={`cmd-p-${p}`}>
                  {p}
                </label>
                {/* a token's or a password's value is masked on screen; saved, it goes to the Keychain */}
                <SecretField id={`cmd-p-${p}`} value={values[p] ?? ''} secret={isSensitiveHeader(p)} onChange={(v) => setValue(p, v)} onEnter={run} />
              </div>
            ))
          )}
        </Section>

        {form.changes && form.command.trim() && (
          <div className={`run-preview ${prod ? 'run-preview-prod' : ''} ${confirm.showsArmed('run') ? 'run-preview-armed' : ''}`} role="note" aria-label="What Run will do">
            <div className="inline">
              {prod && <span className="badge badge-bad">production</span>}
              <b>Runs</b>
              <span className="faint mono cell-wrap">in {form.cwd.trim() || '~'}</span>
            </div>
            <pre className={`mono run-preview-cmd ${prod ? 'text-bad' : ''}`}>{preview}</pre>
          </div>
        )}

        <div className="action-bar">
          {busy ? (
            <button className="btn-secondary" onClick={stop} title="End the command and everything it started">
              Stop
            </button>
          ) : (
            <button
              className={`btn-primary ${confirm.showsArmed('run') ? `${prod ? 'btn-danger-solid' : 'btn-danger btn-on'} btn-wrap` : ''}`}
              disabled={!canRun}
              onClick={run}
              onBlur={confirm.disarm}
              onMouseLeave={confirm.disarm}
            >
              {/* the reason stays on the button: a second click is asked because it changes things */}
              {confirm.showsArmed('run') ? confirmLabel(prod ? 'run it on production: it changes things' : 'run it: it changes things') : 'Run'}
            </button>
          )}
          {busy ? (
            <span className="hint">{running === 'stream' ? 'Streaming its output on the right.' : 'Running…'}</span>
          ) : !form.command.trim() ? (
            <span className="hint">Write a command first.</span>
          ) : missing.length ? (
            <span className="hint">Fill in {missing.join(', ')}.</span>
          ) : timeoutBad ? (
            <span className="hint text-bad">Fix Stop after first.</span>
          ) : form.changes ? (
            <span className="hint text-warn">Changes things: Run asks once more{prod ? ', on production' : ''}.</span>
          ) : (
            <span className="hint">
              <kbd>{RUN_KEY}</kbd> in the command also runs it
            </span>
          )}
        </div>
      </div>

      <div className="right">
        {!result && !busy && (
          <Empty
            title="Nothing run yet"
            hint={
              <>
                Write a command on the left, for example <code>git -C {'{{repo}}'} log --oneline -5</code>, fill in its
                parameters and press <kbd>Run</kbd>. A long-running one (<code>tail -f</code>, <code>kubectl logs -f</code>)
                goes in <b>Stream lines</b>.
              </>
            }
          />
        )}
        {running === 'once' && <div className="status busy">Running…</div>}
        {result && (
          <>
            <div
              className={`status ${
                result.error && result.error !== 'Stopped'
                  ? 'bad'
                  : result.kind === 'stream' && result.running
                    ? 'busy'
                    : result.exitCode === 0
                      ? 'ok'
                      : result.error === 'Stopped'
                        ? ''
                        : 'warn'
              }`}
            >
              <span role="status">
                {result.kind === 'stream' && result.running
                  ? result.starting
                    ? 'Starting… (reading your shell’s environment)'
                    : 'Streaming…'
                  : result.error
                    ? result.error
                    : `Exit code ${result.exitCode ?? 'none (ended by a signal)'}`}
              </span>
              {result.durationMs != null && (
                <>
                  <span className="sep">·</span>
                  <span>{(result.durationMs / 1000).toFixed(1)} s</span>
                </>
              )}
              {result.kind === 'once' && result.truncated && (
                <>
                  <span className="sep">·</span>
                  <span>output cut at 1 MB</span>
                </>
              )}
              {result.kind === 'stream' && result.dropped > 0 && (
                <>
                  <span className="sep">·</span>
                  <span>{plural(result.dropped, 'older line')} dropped</span>
                </>
              )}
            </div>
            {result.kind === 'stream' ? (
              <div className="logs-bar">
                <input aria-label="Show lines with" placeholder="Show lines with…" value={filter} spellCheck={false} onChange={(e) => setFilter(e.target.value)} />
                <button className={`btn-ghost btn-sm ${wrap ? 'btn-on' : ''}`} aria-pressed={wrap} onClick={() => setWrap((w) => !w)} title="Wrap long lines">
                  Wrap
                </button>
                <button className={`btn-ghost btn-sm ${times ? 'btn-on' : ''}`} aria-pressed={times} onClick={() => setTimes((t) => !t)} title="When each line arrived">
                  Times
                </button>
                {!atEnd && (
                  <button
                    className="btn-ghost btn-sm"
                    onClick={() => {
                      following.current = true;
                      setAtEnd(true);
                      const el = outRef.current;
                      if (el) el.scrollTop = el.scrollHeight;
                    }}
                  >
                    Jump to end
                  </button>
                )}
                <CopyButton
                  text={() => shownLines.map((l) => (times ? `${fmtTime(l.at)} ${l.text}` : l.text)).join('\n')}
                  label="Copy"
                  title={result.dropped > 0 ? `The lines shown (${plural(result.dropped, 'older line')} dropped are not kept)` : 'The lines shown'}
                />
                {!result.running && (
                  <button className="btn-ghost btn-sm" onClick={() => setResult(null)}>
                    Clear
                  </button>
                )}
              </div>
            ) : (
              <div className="inline mt-2">
                <CopyButton text={outputText} label="Copy output" />
              </div>
            )}
            {result.kind === 'once' ? (
              <>
                {result.stdout ? <pre className="cmd-out mt-2">{stripAnsi(result.stdout)}</pre> : null}
                {result.stderr ? (
                  <>
                    <div className="hint">Errors and warnings (stderr)</div>
                    <pre className="cmd-out cmd-err">{stripAnsi(result.stderr)}</pre>
                  </>
                ) : null}
                {!result.stdout && !result.stderr && result.ok && <div className="hint">It printed nothing.</div>}
              </>
            ) : result.lines.length === 0 ? (
              !result.running && <div className="hint">It printed nothing.</div>
            ) : shownLines.length === 0 ? (
              <div className="hint">No line has “{filter.trim()}”.</div>
            ) : (
              <pre
                ref={outRef}
                className={`cmd-out cmd-stream mt-2 ${wrap ? '' : 'cmd-nowrap'}`}
                onScroll={(e) => {
                  const el = e.currentTarget;
                  following.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
                  if (following.current !== atEnd) setAtEnd(following.current);
                }}
              >
                {shownLines.map((l) => (
                  <div key={l.n} className={l.err ? 'cmd-err' : undefined}>
                    {times && <span className="faint">{fmtTime(l.at)} </span>}
                    {l.text || ' '}
                  </div>
                ))}
              </pre>
            )}
          </>
        )}
      </div>
    </div>
  );
}
