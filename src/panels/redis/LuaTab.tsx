import { useMemo, useRef, useState } from 'react';
import { CopyButton, OutcomeView, type Outcome } from '../../components/AttemptLog';
import { ConfirmChange } from '../../components/ConfirmChange';
import { SaveAs } from '../../components/SaveAs';
import { Empty, Section, usePersist } from '../../components/ui';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { targetOf } from '../../lib/queryChanges';
import { plural } from '../../lib/text';
import { entries, keyChange, LUA_EXAMPLES, luaNotes, tally, type KeyState } from './lua';

const LS_DRAFT = 'conduit.redis.lua.v1';
const LS_SAVED = 'conduit.redis.scripts.v1';
const TIMES_MAX = 200;
/** Keys read before and after a run. */
const WATCHED_MAX = 20;
/** Characters of a value shown in the table; the title holds more. */
const VALUE_SHOWN = 300;
const MOD_KEY = navigator.platform.includes('Mac') ? '⌘↵' : 'Ctrl↵';

interface Draft {
  script: string;
  keys: string;
  args: string;
}
type Saved = Draft & { name: string };
interface Reply {
  ok: boolean;
  reply?: unknown;
  error?: string;
  ms?: number;
}
interface Result {
  replies: Reply[];
  /** the keys as read around the run */
  keys: { key: string; before: KeyState | null; after: KeyState | null }[];
  /** keys past WATCHED_MAX, not read */
  unread: number;
  /** a script may still be running on the server: it was given up on */
  stuck: boolean;
  /** the server it ran on: the connection may be another by now */
  url: string;
}

type Post = (path: string, body: unknown) => Promise<any>;

function load<T>(key: string, fallback: T): T {
  try {
    return (JSON.parse(localStorage.getItem(key) ?? 'null') as T) ?? fallback;
  } catch {
    return fallback;
  }
}

/** A value as text to compare and show: a set's and a hash's order says nothing. */
function valueText(type: string, value: unknown): string {
  if (typeof value === 'string') return value;
  if (Array.isArray(value) && (type === 'set' || type === 'hash')) return JSON.stringify([...value].map((v) => JSON.stringify(v)).sort().map((v) => JSON.parse(v)));
  if (value && typeof value === 'object' && !Array.isArray(value)) return JSON.stringify(Object.fromEntries(Object.entries(value).sort(([a], [b]) => (a < b ? -1 : 1))));
  return JSON.stringify(value);
}

const replyText = (r: Reply) => (r.ok ? (r.reply === null || r.reply === undefined ? '(nil)' : typeof r.reply === 'string' ? r.reply : JSON.stringify(r.reply, null, 2)) : `Error: ${r.error}`);
const stateText = (s: KeyState | null) => (s ? `${s.value.slice(0, VALUE_SHOWN)}${s.value.length > VALUE_SHOWN ? '…' : ''}` : 'not there');
const ttlText = (s: KeyState | null) => (!s ? '' : s.ttl < 0 ? `${s.type}, no expiry` : `${s.type}, expires in ${s.ttl} s`);

/** Redis → Lua: a script with its KEYS and ARGV, run once or many times in a row, with the keys as
 *  they were before and after. */
export function LuaTab({ url, conn, prod, secrets, post }: { url: string; conn: string; prod: boolean; secrets: string[]; post: Post }) {
  const [draft, setDraft] = useState<Draft>(() => ({ script: '', keys: '', args: '', ...load<Partial<Draft>>(LS_DRAFT, {}) }));
  usePersist(LS_DRAFT, draft, () => JSON.stringify(draft));
  const [saved, setSaved] = useState<Saved[]>(() => {
    const s = load<unknown>(LS_SAVED, []);
    return Array.isArray(s) ? s : [];
  });
  const keepSaved = (next: Saved[]) => {
    setSaved(next);
    localStorage.setItem(LS_SAVED, JSON.stringify(next));
  };
  const [picked, setPicked] = useState('');
  const [times, setTimes] = useState('1');
  const [readOnly, setReadOnly] = useState(false);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [result, setResult] = useState<Result | null>(null);
  const [message, setMessage] = useState('');
  const [cancelling, setCancelling] = useState(false);
  const runId = useRef('');
  const stopped = useRef(false);
  const arm = useArmedConfirm();
  const drop = useArmedConfirm();
  const [asking, setAsking] = useState('');

  const keys = entries(draft.keys);
  const args = entries(draft.args);
  const notes = useMemo(() => luaNotes(draft.script, entries(draft.keys).length, entries(draft.args).length), [draft]);
  const n = /^\d+$/.test(times.trim()) ? Number(times) : 0;
  const badTimes = n < 1 || n > TIMES_MAX;
  const busy = !!outcome?.busy;
  const where = targetOf(url);
  // the confirmation is for this script, on these keys, on this server
  const runKey = [url, draft.script, draft.keys, draft.args, times].join('\n\u0000');
  const ready = !!draft.script.trim() && !badTimes && !busy;
  const set = (d: Partial<Draft>) => setDraft((x) => ({ ...x, ...d }));
  const open = (d: Draft, name = '') => {
    setDraft({ script: d.script, keys: d.keys, args: d.args });
    setPicked(name);
    setResult(null);
    setOutcome(null);
  };

  const read = async (watched: string[]): Promise<(KeyState | null)[]> =>
    Promise.all(
      watched.map(async (key) => {
        const r = await post('get', { url, key });
        if (!r.view) return null;
        return { type: r.view.type, ttl: r.view.ttl, value: valueText(r.view.type, r.view.value), part: r.view.nextCursor != null };
      }),
    );

  const run = async () => {
    arm.disarm();
    setAsking('');
    setOutcome({ ok: true, busy: true, text: n > 1 ? `Running ${n} times…` : 'Running…' });
    const id = `lua-${Date.now().toString(36)}`;
    runId.current = id;
    stopped.current = false;
    const watched = [...new Set(keys)].slice(0, WATCHED_MAX);
    const before = await read(watched);
    if (stopped.current) {
      runId.current = '';
      setCancelling(false);
      setResult(null);
      setOutcome({ ok: false, text: 'Cancelled before it ran' });
      return;
    }
    const argv = [readOnly ? 'EVAL_RO' : 'EVAL', draft.script, String(keys.length), ...keys, ...args];
    const r = await post('cmd-batch', { url, id, argvs: Array.from({ length: n }, () => argv) });
    runId.current = '';
    setCancelling(false);
    if (!r.ok) {
      setResult(null);
      setOutcome({ ok: false, text: String(r.error ?? 'failed'), ms: r.durationMs, detail: r.detail, log: r.log });
      return;
    }
    const replies: Reply[] = r.results;
    const stuck = !!r.cancelled || replies.some((x) => !x.ok && /^no reply within/.test(x.error ?? ''));
    const after = stuck ? before : await read(watched);
    const bad = replies.filter((x) => !x.ok).length;
    setResult({ replies, unread: new Set(keys).size - watched.length, stuck, url, keys: stuck ? [] : watched.map((key, i) => ({ key, before: before[i], after: after[i] })) });
    setOutcome({
      ok: bad < replies.length,
      warn: bad > 0,
      text: r.cancelled ? 'Cancelled' : bad ? `${bad} of ${plural(replies.length, 'run')} failed` : `${plural(replies.length, 'run')} ok`,
      ms: r.durationMs,
      log: r.log,
    });
  };
  const runClick = () => {
    if (!ready) return;
    // the server itself refuses a write then
    if (readOnly) return void run();
    if (prod) return setAsking(runKey);
    if (!arm.isArmed(runKey)) return arm.arm(runKey);
    void run();
  };
  const cancel = async () => {
    setCancelling(true);
    stopped.current = true;
    // pressed as the run starts, this can get there first and find nothing to stop
    const id = runId.current;
    for (let i = 0; i < 50 && runId.current === id; i++) {
      if ((await post('cmd-cancel', { id })).cancelled) return;
      await new Promise((next) => setTimeout(next, 100));
    }
  };
  const kill = async (at: string) => {
    // database 0: a server held by a script takes no SELECT, and the script is the server's, not a database's
    const r = await post('cmd', { url: at.replace(/^(\w+:\/\/[^/]*)\/\d+/, '$1/0'), args: ['SCRIPT', 'KILL'] });
    setMessage(r.ok ? 'The script was stopped on the server.' : /NOTBUSY/.test(String(r.error)) ? 'No script is running on the server any more.' : String(r.error ?? 'failed'));
  };

  const counted = result ? tally(result.replies.map(replyText)) : [];
  return (
    <div className="lua">
      {asking === runKey && (
        <ConfirmChange title={n > 1 ? `Run this script ${n} times?` : 'Run this script?'} where={[conn, where].filter(Boolean).join(' · ')} prod confirm="Run it" onConfirm={() => void run()} onCancel={() => setAsking('')}>
          <p className="confirm-what">A script can change any key. What it changed is not undone.</p>
          <pre className="confirm-text">{draft.script.trim()}</pre>
        </ConfirmChange>
      )}
      <div className="hint m-0 mb-2">Run a Lua script, see what it returns, and what it did to its keys.</div>
      <div className="saved-bar">
        <select
          aria-label="Saved scripts"
          value={picked}
          onChange={(e) => {
            const s = saved.find((x) => x.name === e.target.value);
            if (s) open(s, s.name);
            else setPicked('');
          }}
        >
          <option value="">{saved.length ? 'Open a saved script…' : 'No saved scripts yet'}</option>
          {saved.map((s) => (
            <option key={s.name}>{s.name}</option>
          ))}
        </select>
        <SaveAs
          existing={saved.map((s) => s.name)}
          current={picked}
          suggested={picked}
          canSave={() => (draft.script.trim() ? null : 'Write a script first')}
          onSave={(name) => {
            keepSaved([...saved.filter((s) => s.name !== name), { name, ...draft }]);
            setPicked(name);
            return `Saved "${name}"`;
          }}
          onMessage={setMessage}
        />
        <button
          className={`btn-secondary btn-danger ${drop.showsArmed(picked) ? 'btn-on' : ''}`}
          disabled={!picked}
          onClick={() => {
            if (!drop.isArmed(picked)) return drop.arm(picked);
            drop.disarm();
            keepSaved(saved.filter((s) => s.name !== picked));
            setPicked('');
          }}
          onMouseLeave={drop.disarm}
          onBlur={drop.disarm}
        >
          {drop.showsArmed(picked) ? confirmLabel('delete') : 'Delete'}
        </button>
      </div>
      {message && (
        <div className="hint" role="status">
          {message}
        </div>
      )}
      {!draft.script.trim() && (
        <div className="tpl-group">
          <span className="tpl-type">Start from</span>
          {LUA_EXAMPLES.map((e) => (
            <button type="button" key={e.name} className="chip" onClick={() => open(e)}>
              {e.name}
            </button>
          ))}
        </div>
      )}

      <label htmlFor="redis-lua">Script</label>
      <textarea
        id="redis-lua"
        rows={8}
        value={draft.script}
        spellCheck={false}
        placeholder={"return redis.call('GET', KEYS[1])"}
        onChange={(e) => set({ script: e.target.value })}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) runClick();
        }}
      />
      {notes.map((x, i) => (
        <div key={i} className="hint text-warn">
          Line {x.line}: {x.text}
        </div>
      ))}
      <div className="lua-in">
        <div>
          <label htmlFor="redis-lua-keys">KEYS, one per line</label>
          <textarea id="redis-lua-keys" rows={2} value={draft.keys} spellCheck={false} placeholder="stock:42" onChange={(e) => set({ keys: e.target.value })} />
        </div>
        <div>
          <label htmlFor="redis-lua-args">ARGV, one per line</label>
          <textarea id="redis-lua-args" rows={2} value={draft.args} spellCheck={false} placeholder="1" onChange={(e) => set({ args: e.target.value })} />
        </div>
      </div>
      <div className="inline mt-2">
        {busy ? (
          <button className="btn-secondary" disabled={cancelling || !runId.current} onClick={cancel}>
            {cancelling ? 'Cancelling…' : 'Cancel'}
          </button>
        ) : (
          <button className={`btn-primary ${arm.showsArmed(runKey) ? 'btn-danger btn-on btn-wrap' : ''}`} disabled={!ready} onClick={runClick} onBlur={arm.disarm} onMouseLeave={arm.disarm}>
            {arm.showsArmed(runKey) ? confirmLabel(n > 1 ? `run it ${n} times` : 'run it', where) : 'Run'}
          </button>
        )}
        <label className="check" title={`Run it this many times in a row, 1 to ${TIMES_MAX}, and count the replies: what the second caller gets, and the hundredth`}>
          Times
          <input id="redis-lua-times" className="w-xs" inputMode="numeric" value={times} aria-invalid={badTimes} onChange={(e) => setTimes(e.target.value)} />
        </label>
        <label className="check" title="Sent as EVAL_RO (Redis 7 and later): the server refuses the script's first write">
          <input type="checkbox" checked={readOnly} onChange={(e) => setReadOnly(e.target.checked)} />
          Only read
        </label>
        {badTimes ? (
          <span className="hint m-0 text-bad">
            Times is 1 to {TIMES_MAX}.
          </span>
        ) : (
          <span className="hint m-0">{draft.script.trim() ? (readOnly ? 'The server refuses any write.' : <><kbd>{MOD_KEY}</kbd> runs; it asks once more, since a script can write.</>) : 'Write a script first.'}</span>
        )}
      </div>

      <OutcomeView o={outcome} secrets={secrets} />
      {result?.stuck && (
        <div className="status warn">
          <span>The script may still be running on the server, and Redis answers nobody until it ends.</span>
          <button className="btn-secondary btn-sm" onClick={() => void kill(result.url)} title="SCRIPT KILL: stops the script running on the server now, whoever started it. Redis refuses it once the script has written something">
            Stop it on {targetOf(result.url)}
          </button>
        </div>
      )}
      {result && !busy ? (
        <>
          <Section title="Returned" actions={<CopyButton label="Copy" title="Copy the replies" text={() => counted.map((t) => t.reply).join('\n')} />}>
            <table className="rtable lua-replies">
              <tbody>
                {counted.slice(0, 50).map((t) => (
                  <tr key={t.reply}>
                    {result.replies.length > 1 && <td className="faint">{t.n} ×</td>}
                    <td className="cell-wrap">
                      <pre>{t.reply}</pre>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            {counted.length > 50 && <div className="hint">{plural(counted.length - 50, 'more different reply', 'more different replies')} not listed.</div>}
          </Section>
          {result.keys.length > 0 && (
            <Section title="Keys, before and after">
              <div className="table-scroll">
                <table className="rtable lua-keys">
                  <thead>
                    <tr>
                      <th>Key</th>
                      <th>Before</th>
                      <th>After</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {result.keys.map((k) => {
                      const change = keyChange(k.before, k.after);
                      return (
                        <tr key={k.key}>
                          <td className="mono">{k.key}</td>
                          {[k.before, k.after].map((s, i) => (
                            <td key={i} title={s?.value.slice(0, 4000)}>
                              {stateText(s)}
                              <div className="faint">{ttlText(s)}</div>
                            </td>
                          ))}
                          <td>
                            <span className={`badge ${/^(no change|not there)/.test(change) ? '' : 'badge-ok'}`}>{change}</span>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
              {result.unread > 0 && <div className="hint">Only the first {WATCHED_MAX} keys are compared.</div>}
            </Section>
          )}
        </>
      ) : (
        !outcome && <Empty compact title="Nothing run yet" hint="What the script returns, and its keys before and after, appear here." />
      )}
    </div>
  );
}
