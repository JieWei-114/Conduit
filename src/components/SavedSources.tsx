import { useMemo, useState, type ReactNode } from 'react';
import { SaveAs } from './SaveAs';
import { AiReadToggle } from './ui';
import { confirmLabel, useArmedConfirm } from '../hooks/useArmedConfirm';

/** The saved-sources pieces Metrics, Config and Logs share (and Diag's saved boards): the list
 *  kept under one key, the bar to open, save and delete one with its "AI can read" box, and the
 *  picker of a registered command with its parameters. */

export const LS_COMMANDS = 'conduit.commands.v1';

export function loadJson<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}

/** The `{{name}}` placeholders of a registered command, as the Commands panel reads them. */
export function placeholders(command: string): string[] {
  const out: string[] = [];
  for (const m of command.matchAll(/\{\{[ \t]*([A-Za-z0-9_.-]+)[ \t]*\}\}/g)) if (!out.includes(m[1])) out.push(m[1]);
  return out;
}

export interface Registered {
  name: string;
  command: string;
  cwd?: string;
  changes?: boolean;
  mode?: string;
}

/** The commands registered in the Commands panel that a source may run: never one that changes
 *  things, and, unless `streams`, only one that runs once to its end. Parsed again only when the
 *  saved list changed, not on every render (a scrape re-renders up to once a second). */
export function useRegistered(streams = false): Registered[] {
  const raw = localStorage.getItem(LS_COMMANDS);
  return useMemo(() => {
    let all: Registered[] = [];
    try {
      all = JSON.parse(raw ?? 'null') ?? [];
    } catch {
      all = [];
    }
    return all.filter((c) => !c.changes && (streams || c.mode !== 'stream'));
  }, [raw, streams]);
}

type Saved<F> = F & { name: string; aiRead?: boolean };

/** A list of saved sources kept under `key`: which one is open, and saving, deleting and marking
 *  one "AI can read". `loose` names the fields a source can change without counting as another
 *  source: saving it again keeps its "AI can read" (a Prometheus source's last query). */
export function useSavedSources<F extends object>(key: string, blank: F, loose: (keyof F)[] = []) {
  const [saved, setSaved] = useState<Saved<F>[]>(() => loadJson(key, []));
  const [picked, setPicked] = useState('');
  const current = saved.find((s) => s.name === picked);

  const persist = (next: Saved<F>[]) => {
    setSaved(next);
    localStorage.setItem(key, JSON.stringify(next));
  };
  /** A saved source's form, without its name and flag. */
  const formOf = (s: Saved<F>): F => {
    const { name: _n, aiRead: _a, ...f } = s;
    return { ...blank, ...(f as F) };
  };
  const firm = (f: F) => {
    const o = { ...blank, ...f } as Record<string, unknown>;
    for (const k of loose) delete o[k as string];
    return JSON.stringify(o);
  };
  /** Whether `form` is the saved source `s` as it was saved. */
  const same = (s: Saved<F> | undefined, form: F) => !!s && firm(formOf(s)) === firm(form);
  const save = (name: string, form: F) => {
    const old = saved.find((s) => s.name === name);
    // saved again unchanged, it keeps "AI can read"; a changed source starts unticked
    const keep = same(old, form) ? old?.aiRead : undefined;
    persist([...saved.filter((s) => s.name !== name), { ...form, name, aiRead: keep } as Saved<F>].sort((a, b) => a.name.localeCompare(b.name)));
    setPicked(name);
  };
  const remove = (name: string) => {
    persist(saved.filter((s) => s.name !== name));
    if (picked === name) setPicked('');
    // gone from the file at once: the assistant goes by the file
    void (window as unknown as { __conduitFlush?: () => Promise<void> }).__conduitFlush?.();
  };
  const setAiRead = (name: string, on: boolean) => persist(saved.map((s) => (s.name === name ? { ...s, aiRead: on } : s)));
  return { saved, picked, setPicked, current, persist, formOf, same, save, remove, setAiRead };
}

/** The row above a panel's form: open a saved source, save the form under a name, delete the one
 *  open (a second click confirms), and, when `aiHint` is given, whether the assistant may read it. */
export function SavedBar<F extends object>({
  sources,
  what = 'source',
  canSave,
  onSave,
  onOpen,
  onMessage,
  aiHint,
}: {
  sources: ReturnType<typeof useSavedSources<F>>;
  /** what one saved item is called: "source", "board" */
  what?: string;
  canSave: () => string | null;
  onSave: (name: string) => void;
  onOpen: (form: F, name: string) => void;
  onMessage: (message: string) => void;
  /** what "AI can read" means for the open item; left out, there is no such box */
  aiHint?: (s: Saved<F>) => ReactNode;
}) {
  const { saved, picked, setPicked, current } = sources;
  const confirm = useArmedConfirm();
  return (
    <>
      <div className="saved-bar">
        <select
          value={picked}
          aria-label={`Saved ${what}s`}
          onChange={(e) => {
            setPicked(e.target.value);
            const s = saved.find((x) => x.name === e.target.value);
            if (s) onOpen(sources.formOf(s), s.name);
          }}
        >
          <option value="">{saved.length ? `Open a saved ${what}…` : `No saved ${what}s yet`}</option>
          {saved.map((s) => (
            <option key={s.name} value={s.name}>
              {s.name}
              {aiHint && s.aiRead ? ' (AI can read)' : ''}
            </option>
          ))}
        </select>
        <SaveAs suggested={picked} existing={saved.map((s) => s.name)} current={picked} canSave={canSave} onSave={onSave} onMessage={onMessage} />
        <button
          className={`btn-secondary btn-danger ${confirm.showsArmed(picked) ? 'btn-on' : ''}`}
          disabled={!picked}
          title={picked ? `Delete the saved ${what} ${picked}` : `Open a saved ${what} to delete it`}
          onClick={() => {
            if (!confirm.isArmed(picked)) return confirm.arm(picked);
            confirm.disarm();
            sources.remove(picked);
            onMessage(`Deleted "${picked}"`);
          }}
          onBlur={confirm.disarm}
          onMouseLeave={confirm.disarm}
        >
          {confirm.showsArmed(picked) ? confirmLabel('delete') : 'Delete'}
        </button>
      </div>
      {current && aiHint && <AiReadToggle name={current.name} checked={!!current.aiRead} onChange={(on) => sources.setAiRead(current.name, on)} hint={aiHint(current)} />}
    </>
  );
}

/** A registered command to read from, with a field for each of its `{{parameters}}`. */
export function RegisteredCommandPicker({
  id,
  registered,
  command,
  onCommand,
  values,
  onValue,
  onEnter,
  example,
}: {
  /** the fields' id prefix: `met`, `cfg`, `logs` */
  id: string;
  registered: Registered[];
  command: string;
  onCommand: (name: string) => void;
  values: Record<string, string>;
  onValue: (param: string, value: string) => void;
  onEnter?: () => void;
  /** what to say while no command is picked: how to register a fitting one */
  example: ReactNode;
}) {
  const chosen = registered.find((c) => c.name === command);
  return (
    <>
      <label htmlFor={`${id}-command`}>Registered command</label>
      <select id={`${id}-command`} value={command} onChange={(e) => onCommand(e.target.value)}>
        <option value="">{registered.length ? 'Pick a command…' : 'No registered commands yet'}</option>
        {registered.map((c) => (
          <option key={c.name} value={c.name}>
            {c.name}
          </option>
        ))}
      </select>
      {chosen ? <div className="cmd-preview mt-1">{chosen.command}</div> : <div className="hint">{example}</div>}
      {(chosen ? placeholders(chosen.command) : []).map((p) => (
        <div key={p} className="row mt-2">
          <label className="w-md m-0 mono" htmlFor={`${id}-p-${p}`}>
            {p}
          </label>
          <input
            id={`${id}-p-${p}`}
            value={values[p] ?? ''}
            spellCheck={false}
            onChange={(e) => onValue(p, e.target.value)}
            onKeyDown={onEnter ? (e) => e.key === 'Enter' && onEnter() : undefined}
          />
        </div>
      ))}
    </>
  );
}
