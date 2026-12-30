import { NavTop } from '../../components/Fold';
import { useFold } from '../../lib/folds';
import { Here, Icon, toneOf } from '../../components/Icon';
import { onOpenItem } from '../../lib/nav';
import { MAX_RANDOM, opensslFor, randomText, sizeProblem, type RandomFormat } from './random';
import { useEffect, useState } from 'react';
import { Empty, LongField, PanelBoundary, PanelHead, useActiveInView } from '../../components/ui';
import { CopyButton } from '../../components/AttemptLog';
import { useExample } from '../../hooks/useExample';
import RecipeEditor from './RecipeEditor';
import { useAiPrepare, type AiTag } from '../../ai/assistant';
import { addFlags } from '../../ai/AiFlags';
import type { Step } from '../../lib/recipes';
import type { Var } from '../../lib/vars';
import { formatJson } from '../../lib/json';
import { localStamp, readUnix, relative, UNIT_NAMES, utcStamp, zoneName, type TimeUnit } from './timeFormat';
import { describeCron, nextRuns, parseCron } from './cron';
import { jwtState, readJwt, TIME_CLAIMS } from './jwt';

const LS_TOOL = 'conduit.utils.tool.v1';

// ── tiny helpers ────────────────────────────────────────────────────────────
const b64utf8 = (s: string) => btoa(unescape(encodeURIComponent(s)));

/** Bytes from standard Base64 or base64url (`-`/`_`), with or without `=` padding; whitespace ignored. */
function b64bytes(input: string): Uint8Array {
  let s = input.replace(/\s+/g, '').replace(/-/g, '+').replace(/_/g, '/');
  if (!/^[A-Za-z0-9+/]*={0,2}$/.test(s)) {
    const bad = s.match(/[^A-Za-z0-9+/=]/)?.[0];
    throw new Error(bad ? `not Base64: unexpected character "${bad}"` : 'not Base64: "=" padding only belongs at the end');
  }
  s = s.replace(/=+$/, '');
  if (s.length % 4 === 1) throw new Error('not Base64: the length is one character too long or too short');
  s += '='.repeat((4 - (s.length % 4)) % 4);
  const bin = atob(s);
  return Uint8Array.from(bin, (c) => c.charCodeAt(0));
}
function unb64utf8(s: string): string {
  const bytes = b64bytes(s);
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    throw new Error(`valid Base64, but the ${bytes.length} decoded bytes are not UTF-8 text. Hex: ${toHexBytes(bytes)}`);
  }
}

function toHexBytes(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((b) => b.toString(16).padStart(2, '0'))
    .join(' ');
}
function toHex(s: string): string {
  return toHexBytes(new TextEncoder().encode(s));
}
function fromHex(s: string): string {
  const clean = s.replace(/0x/gi, '').replace(/[\s,]+/g, '');
  if (!/^[0-9a-f]*$/i.test(clean)) throw new Error(`not hex: unexpected character "${clean.match(/[^0-9a-f]/i)?.[0]}"`);
  if (clean.length % 2) throw new Error('odd number of hex digits');
  const bytes = new Uint8Array(clean.length / 2);
  for (let i = 0; i < bytes.length; i++) bytes[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    throw new Error('valid hex, but the bytes are not UTF-8 text');
  }
}

/** A lone surrogate (half an emoji, say) has no UTF-8 form: name it instead of a bare URIError. */
function utf8Guard<T>(fn: () => T): T {
  try {
    return fn();
  } catch (e) {
    if (e instanceof URIError) throw new Error(`${e.message}: the text has a lone surrogate (half a character), or a malformed %-escape`);
    throw e;
  }
}

function browserNow(): number {
  return Date.now();
}
/** The output of `fn` for `input`, or why there is none. */
interface Out {
  value: string;
  error?: string;
}
function safe(fn: () => string, input: string): Out {
  if (!input.trim()) return { value: '' };
  try {
    return { value: fn() };
  } catch (e) {
    return { value: '', error: (e as Error).message || String(e) };
  }
}

/** An output with its Copy button, or why there is none (never copied): an error, or with `soft`
 *  a quiet hint, for a direction tried on every input that is often not meant (Base64 decode of
 *  plain text). */
function CopyOut({ value, error, soft }: { value: string; error?: string; soft?: boolean }) {
  if (error) return <div className={soft ? 'hint m-0' : 'error'}>{error}</div>;
  if (!value) return null;
  return (
    <div className="util-out">
      <pre>{value}</pre>
      <CopyButton text={value} />
    </div>
  );
}

type Tool = 'recipe' | 'jwt' | 'base64' | 'hex' | 'url' | 'json' | 'time' | 'cron' | 'uuid' | 'random';
/** The tools, by group: a group starts where `group` is set. */
const NAV: { id: Tool; label: string; desc: string; group?: string }[] = [
  { id: 'recipe', group: 'Recipes', label: 'Recipe', desc: 'Chain steps such as encode, hash, sign or encrypt. Each step takes the previous output, and runs as you edit.' },
  { id: 'jwt', group: 'Decode & format', label: 'JWT', desc: 'Read a JWT: its header, its claims, and when it expires. Decoded in this window; the token is not sent anywhere.' },
  { id: 'base64', label: 'Base64', desc: 'Encode text to Base64 and decode Base64 back to text, UTF-8 safe.' },
  { id: 'hex', label: 'Hex', desc: 'Convert text to space-separated hex bytes and back.' },
  { id: 'url', label: 'URL encode', desc: 'Percent-encode or decode a query string value or path segment.' },
  { id: 'json', label: 'JSON format', desc: 'Pretty-print JSON with 2-space indent, or minify it to one line.' },
  { id: 'time', group: 'Time', label: 'Timestamp', desc: 'Translate a Unix timestamp (s, ms, µs or ns) into UTC and local time, and back again.' },
  { id: 'cron', label: 'Cron explainer', desc: 'Check a cron expression, read it back in words, and see its next runs.' },
  { id: 'uuid', group: 'Generate', label: 'UUID v4', desc: 'Generate throwaway random UUIDs for test data and fixtures.' },
  { id: 'random', label: 'Random', desc: 'Random secrets and keys as openssl rand makes them (hex, Base64), or passwords.' },
];

const TONE: Record<string, string | undefined> = {};
let group = '';
for (const n of NAV) TONE[n.id] = toneOf((group = n.group ?? group));
const HERE = Object.fromEntries(NAV.map((n) => [n.id, { icon: n.id, tone: TONE[n.id] }]));

export default function UtilsPanel() {
  // the tool last used comes back when the panel opens again
  const [sel, setSelState] = useState<Tool>(() => {
    try {
      const t = localStorage.getItem(LS_TOOL);
      return NAV.some((n) => n.id === t) ? (t as Tool) : 'recipe';
    } catch {
      return 'recipe';
    }
  });
  const navlist = useActiveInView(sel);
  const [fold] = useFold('utils.nav');
  const setSel = (t: Tool) => {
    setSelState(t);
    try {
      localStorage.setItem(LS_TOOL, t);
    } catch {
      /* not kept: the panel opens on Recipe next time */
    }
  };
  const [starter, setStarter] = useState<{ id: string; n: number } | null>(null);
  const [prepared, setPrepared] = useState<{ tag: AiTag; draft: { input: string; steps: Step[]; vars: Var[] }; n: number } | null>(null);
  useAiPrepare('utils', (tag, d: { input?: string; steps: { op: string; params?: Record<string, string> }[]; vars?: { name: string; value?: string | null; secret?: boolean | null }[] }) => {
    setSel('recipe');
    setPrepared((p) => ({
      tag,
      n: (p?.n ?? 0) + 1,
      draft: {
        input: d.input ?? '',
        steps: d.steps.map((s) => ({ op: s.op, params: s.params ?? {} })),
        vars: (d.vars ?? []).map((v) => ({ name: v.name, value: v.secret ? '' : (v.value ?? ''), secret: !!v.secret })),
      },
    }));
    if (tag.needs?.length) addFlags('Utils', tag.needs, tag.id);
  });
  useExample<{ template: string }>('utils', (d) => {
    setSel('recipe');
    setStarter((s) => ({ id: d.template, n: (s?.n ?? 0) + 1 }));
  });
  const [b64in, setB64in] = useState('');
  const [hexin, setHexin] = useState('');
  const [urlin, setUrlin] = useState('');
  // a tool opened from ⌘K (a recipe opens its tool, then the editor picks it)
  useEffect(() => onOpenItem('utils-tool', (id) => NAV.some((n) => n.id === id) && setSel(id as Tool)));
  useEffect(() => onOpenItem('recipe', () => setSel('recipe')));
  const [jsonin, setJsonin] = useState('');
  const [ts, setTs] = useState('');
  const [tsUnit, setTsUnit] = useState<TimeUnit | 'auto'>('auto');
  const [cron, setCron] = useState('');
  const [cronUtc, setCronUtc] = useState(false);
  const [jwtIn, setJwtIn] = useState('');
  const [uuids, setUuids] = useState<string[]>([]);
  const [randFormat, setRandFormat] = useState<RandomFormat>('hex');
  const [randSize, setRandSize] = useState('32');
  const [randoms, setRandoms] = useState<string[]>([]);
  const [randError, setRandError] = useState('');
  const randProblem = sizeProblem(randSize, randFormat.startsWith('password'));
  // made here, not inside the state update: a value that cannot be made says why on the page
  // instead of failing while the panel draws (which took the whole panel down)
  const makeRandom = () => {
    if (randProblem) return;
    let value: string;
    try {
      value = randomText(randFormat, Number(randSize));
    } catch (e) {
      return setRandError(`Not generated: ${(e as Error).message}.`);
    }
    setRandError('');
    setRandoms((r) => [value, ...r].slice(0, 20));
  };

  // one moment for every relative time on screen in this render
  const now = browserNow();
  const zone = zoneName();
  const timeLines = (d: Date, ms: number) =>
    [`UTC       ${utcStamp(d)}`, `local     ${localStamp(d)}${zone ? ` (${zone})` : ''}`, `relative  ${relative(ms, now)}`, `unix      ${Math.floor(ms / 1000)} s · ${Math.round(ms)} ms`].join('\n');
  const tsRead = readUnix(ts, tsUnit);
  const tsOut = safe(() => {
    const t = ts.trim();
    if (tsRead) {
      const d = new Date(tsRead.ms);
      if (Number.isNaN(d.getTime())) throw new Error(`${t} is out of the range a date can hold.`);
      return timeLines(d, tsRead.ms);
    }
    if (/^[-+]?[\d_.]+$/.test(t)) throw new Error(`${t} is not a number this can read: digits, with one decimal point at most.`);
    const d = new Date(t);
    if (Number.isNaN(d.getTime())) throw new Error('Not a number or a date this browser can read, e.g. 1700000000 or 2026-08-17T10:00:00Z.');
    return timeLines(d, d.getTime());
  }, ts);

  const cronView = ((): { words: string; runs: Date[] } | { error: string } | null => {
    if (!cron.trim()) return null;
    try {
      const c = parseCron(cron);
      return { words: describeCron(c).join(' · '), runs: nextRuns(c, new Date(now), 5, cronUtc) };
    } catch (e) {
      return { error: (e as Error).message };
    }
  })();

  const jwt = (() => {
    if (!jwtIn.trim()) return null;
    try {
      return { t: readJwt(jwtIn) };
    } catch (e) {
      return { error: (e as Error).message };
    }
  })();
  const jwtTime = (v: unknown) =>
    typeof v === 'number' && Number.isFinite(v) ? `${localStamp(new Date(v * 1000))} · ${relative(v * 1000, now)}` : null;

  const title = (id: Tool) => {
    const n = NAV.find((x) => x.id === id)!;
    return <PanelHead title={n.label} tagline={n.desc} />;
  };

  return (
    <div className={`navlay ${fold ? 'nav-folded' : ''}`}>
      <div className="navlist" ref={navlist}>
        <NavTop title="Utils" fold="utils.nav" />
        {NAV.map((n) => [
          n.group && (
            <div key={`g-${n.group}`} className="navlist-label">
              {n.group}
            </div>
          ),
          <button
            type="button"
            key={n.id}
            className={`navitem ${sel === n.id ? 'active' : ''}`}
            aria-pressed={sel === n.id}
            title={fold ? n.label : undefined}
            onClick={() => setSel(n.id)}
          >
            <Icon name={n.id} tone={TONE[n.id]} />
            <span className="nav-name">{n.label}</span>
          </button>,
        ])}
      </div>

      <Here.Provider value={HERE[sel]}>
      <div className="navcontent">
        <div className="navcontent-inner">
        {/* kept while another tool is shown: a recipe the assistant prepared waits here */}
        <div hidden={sel !== 'recipe'}>
          {title('recipe')}
          <RecipeEditor starter={starter} prepared={prepared} />
        </div>

        {/* one tool that fails to draw says so in its place; the panel and the recipe stay */}
        <PanelBoundary key={sel} tool name={NAV.find((t) => t.id === sel)?.label ?? 'Utils'}>

        {sel === 'jwt' && (
          <>
            {title('jwt')}
            <textarea rows={4} className="mono" value={jwtIn} spellCheck={false} aria-label="JWT" placeholder="eyJhbGciOi…  (Bearer and Authorization: are dropped)" onChange={(e) => setJwtIn(e.target.value)} />
            {!jwt ? (
              <Empty title="No token yet" hint="Paste a JWT above, alone or as a whole Authorization header. It is decoded in this window and never sent anywhere." />
            ) : 'error' in jwt ? (
              <div className="error">{jwt.error}</div>
            ) : (
              (() => {
                const { header, payload, signature } = jwt.t;
                const st = jwtState(payload, now);
                const [cls, words] =
                  st.kind === 'expired'
                    ? ['jwt-exp', `Expired ${relative(st.at, now)}`]
                    : st.kind === 'not-yet'
                      ? ['jwt-exp', `Not valid yet: from ${localStamp(new Date(st.from))} (${relative(st.from, now)})`]
                      : ['jwt-ok', st.until !== undefined ? `Valid: expires ${relative(st.until, now)}` : 'Valid: no exp, it never expires'];
                return (
                  <>
                    <div className={`jwt mt-3 ${st.kind === 'valid' ? '' : 'jwt-bad'}`}>
                      <table className="jwt-table">
                        <tbody>
                          <tr>
                            <td className="jwt-k">state</td>
                            <td className={cls} role="status">
                              {words}
                            </td>
                          </tr>
                          {Object.entries(header).map(([k, v]) => (
                            <tr key={`h-${k}`}>
                              <td className="jwt-k">{k}</td>
                              <td>{typeof v === 'object' ? JSON.stringify(v) : String(v)}</td>
                            </tr>
                          ))}
                          <tr>
                            <td className="jwt-k">signature</td>
                            <td>{signature ? 'present, not checked here (a recipe\'s JWT verify step checks it)' : 'none: an unsigned token'}</td>
                          </tr>
                          <tr className="jwt-divider">
                            <td colSpan={2} />
                          </tr>
                          {Object.entries(payload).map(([k, v]) => {
                            const when = (TIME_CLAIMS as readonly string[]).includes(k) ? jwtTime(v) : null;
                            return (
                              <tr key={`p-${k}`}>
                                <td className="jwt-k">{k}</td>
                                <td>
                                  {typeof v === 'object' ? JSON.stringify(v) : String(v)}
                                  {when && <div className="hint m-0">{when}</div>}
                                </td>
                              </tr>
                            );
                          })}
                        </tbody>
                      </table>
                    </div>
                    <label>Header</label>
                    <CopyOut value={JSON.stringify(header, null, 2)} />
                    <label>Payload</label>
                    <CopyOut value={JSON.stringify(payload, null, 2)} />
                  </>
                );
              })()
            )}
          </>
        )}

        {sel === 'base64' && (
          <>
            {title('base64')}
            <textarea rows={3} value={b64in} spellCheck={false} aria-label="Text or Base64" placeholder="text or base64…" onChange={(e) => setB64in(e.target.value)} />
            {b64in.trim() ? (
              <>
                <label>Encoded</label>
                <CopyOut {...safe(() => utf8Guard(() => b64utf8(b64in)), b64in)} />
                <label>Decoded</label>
                <div className="hint">Standard Base64 or base64url (<code className="mono">-</code>/<code className="mono">_</code>), padding optional.</div>
                <CopyOut soft {...safe(() => unb64utf8(b64in), b64in)} />
              </>
            ) : (
              <Empty title="No input yet" hint="Paste text or a Base64 string above. Both directions are computed as you type." />
            )}
          </>
        )}

        {sel === 'hex' && (
          <>
            {title('hex')}
            <textarea rows={3} value={hexin} spellCheck={false} aria-label="Text or hex" placeholder="text, or: 68 65 6c 6c 6f" onChange={(e) => setHexin(e.target.value)} />
            {hexin.trim() ? (
              <>
                <label>Text as hex</label>
                <CopyOut {...safe(() => toHex(hexin), hexin)} />
                <label>Hex as text</label>
                <div className="hint">Accepts spaces, commas and <code className="mono">0x</code> prefixes.</div>
                <CopyOut {...safe(() => fromHex(hexin), hexin)} />
              </>
            ) : (
              <Empty title="No input yet" hint="Type text to see its bytes, or paste hex bytes to read them back as text." />
            )}
          </>
        )}

        {sel === 'url' && (
          <>
            {title('url')}
            <textarea rows={3} value={urlin} spellCheck={false} aria-label="Value to encode or decode" placeholder="value with spaces & symbols…" onChange={(e) => setUrlin(e.target.value)} />
            {urlin.trim() ? (
              <>
                <label>Encoded</label>
                <div className="hint">Percent-encoded with <code className="mono">encodeURIComponent</code>, safe for a query value.</div>
                <CopyOut {...safe(() => utf8Guard(() => encodeURIComponent(urlin)), urlin)} />
                <label>Decoded</label>
                <CopyOut {...safe(() => utf8Guard(() => decodeURIComponent(urlin)), urlin)} />
              </>
            ) : (
              <Empty title="No input yet" hint="Paste a raw value or an already-encoded one. Both directions are computed as you type." />
            )}
          </>
        )}

        {sel === 'json' && (
          <>
            {title('json')}
            <textarea rows={6} value={jsonin} spellCheck={false} aria-label="JSON" placeholder='{"a":1,"b":[2,3]}' onChange={(e) => setJsonin(e.target.value)} />
            {jsonin.trim() ? (
              <>
                <label>Pretty</label>
                <CopyOut {...safe(() => formatJson(jsonin, 2), jsonin)} />
                <label>Minified</label>
                <CopyOut {...safe(() => formatJson(jsonin, 0), jsonin)} />
              </>
            ) : (
              <Empty title="No JSON yet" hint="Paste a JSON object or array above to get an indented and a one-line version." />
            )}
          </>
        )}

        {sel === 'time' && (
          <>
            {title('time')}
            <label>Timestamp or date</label>
            <LongField value={ts} spellCheck={false} aria-label="Timestamp or date" placeholder="1700000000  ·  or  2026-08-17T10:00:00Z" onChange={setTs} />
            <div className="inline mt-2">
              <div className="seg seg-sm" role="group" aria-label="Unit">
                {(
                  [
                    ['auto', 'Auto'],
                    ['s', 's'],
                    ['ms', 'ms'],
                    ['us', 'µs'],
                    ['ns', 'ns'],
                  ] as const
                ).map(([id, label]) => (
                  <button key={id} type="button" className={tsUnit === id ? 'on' : ''} aria-pressed={tsUnit === id} title={id === 'auto' ? 'Guess the unit from the number of digits' : `Read the number as ${UNIT_NAMES[id]}`} onClick={() => setTsUnit(id)}>
                    {label}
                  </button>
                ))}
              </div>
              <span className="hint m-0">
                {tsRead
                  ? `Read as ${UNIT_NAMES[tsRead.unit]}${tsRead.guessed ? ' (from its size; pick a unit if that is wrong)' : ''}.`
                  : 'Up to 11 digits are seconds, 12–14 milliseconds, 15–17 microseconds, more nanoseconds.'}
              </span>
            </div>
            <div className="inline mt-2">
              <button className="btn-secondary btn-sm" onClick={() => setTs(String(Math.floor(browserNow() / 1000)))}>Now (s)</button>
              <button className="btn-secondary btn-sm" onClick={() => setTs(String(browserNow()))}>Now (ms)</button>
            </div>
            {ts.trim() ? (
              <div className="mt-3">
                <CopyOut {...tsOut} />
              </div>
            ) : (
              <Empty
                title="No timestamp yet"
                hint={<>Enter a Unix timestamp such as 1700000000 or an ISO date, or press <kbd>Now (s)</kbd> to start from the current time.</>}
              />
            )}
          </>
        )}

        {sel === 'cron' && (
          <>
            {title('cron')}
            <label>Expression</label>
            <LongField value={cron} spellCheck={false} aria-label="Cron expression" placeholder="*/5 9-17 * * MON-FRI" onChange={setCron} />
            <div className="hint">
              Five fields: minute, hour, day-of-month, month, day-of-week (0 or 7 is Sunday; names such as MON-FRI and JAN work). Six with seconds first, as Spring and Quartz write it (Quartz numbers days 1–7 from Sunday: use names there). Also @hourly, @daily, @weekly, @monthly, @yearly.
            </div>
            {cronView ? (
              'words' in cronView ? (
                <div className="mt-3">
                  <CopyOut value={cronView.words} />
                  <div className="inline mt-3">
                    <label className="m-0">Next runs</label>
                    <div className="seg seg-sm" role="group" aria-label="Time zone it runs in">
                      <button type="button" className={!cronUtc ? 'on' : ''} aria-pressed={!cronUtc} title="The machine running it uses this computer's time zone" onClick={() => setCronUtc(false)}>
                        Runs in local time
                      </button>
                      <button type="button" className={cronUtc ? 'on' : ''} aria-pressed={cronUtc} title="The machine running it uses UTC (a Kubernetes CronJob without timeZone, most servers)" onClick={() => setCronUtc(true)}>
                        Runs in UTC
                      </button>
                    </div>
                  </div>
                  {cronView.runs.length ? (
                    <table className="cron-runs stack-table mt-2">
                      <thead>
                        <tr>
                          <th>Local{zone ? ` (${zone})` : ''}</th>
                          <th>UTC</th>
                          <th>From now</th>
                        </tr>
                      </thead>
                      <tbody>
                        {cronView.runs.map((d) => (
                          <tr key={d.getTime()} className="stack-row">
                            <td data-label="Local">{localStamp(d)}</td>
                            <td data-label="UTC">{utcStamp(d)}</td>
                            <td data-label="From now">{relative(d.getTime(), now)}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  ) : (
                    <div className="hint">It never runs in the next eight years: no date matches (February 31st, say).</div>
                  )}
                </div>
              ) : (
                <div className="mt-3">
                  <CopyOut value="" error={cronView.error} />
                </div>
              )
            ) : (
              <Empty title="No expression yet" hint="Enter a cron expression above to check it, read back the schedule it describes and see when it runs next." />
            )}
          </>
        )}

        {sel === 'random' && (
          <>
            {title('random')}
            <div className="hint mb-2">
              From <code className="mono">crypto.getRandomValues()</code>, the system's cryptographically secure generator. Nothing is sent anywhere or kept after you leave.
            </div>
            <div className="seg seg-sm seg-wrap" role="group" aria-label="Format">
              {(
                [
                  ['hex', 'Hex'],
                  ['base64', 'Base64'],
                  ['base64url', 'Base64url'],
                  ['password', 'Password'],
                  ['password-symbols', 'Password + symbols'],
                ] as const
              ).map(([id, label]) => (
                <button key={id} type="button" className={randFormat === id ? 'on' : ''} aria-pressed={randFormat === id} onClick={() => setRandFormat(id)}>
                  {label}
                </button>
              ))}
            </div>
            <div className="inline mt-2">
              <label htmlFor="rand-size" className="m-0">
                {randFormat.startsWith('password') ? 'Characters' : 'Bytes'}
              </label>
              <input
                id="rand-size"
                className="w-xs"
                // text, not a number field: kept as typed (the reason beside it names anything else)
                // and never changed by the scroll wheel
                inputMode="numeric"
                spellCheck={false}
                value={randSize}
                aria-invalid={!!randProblem}
                aria-describedby="rand-size-why"
                onChange={(e) => setRandSize(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && makeRandom()}
              />
              <button className="btn-primary" disabled={!!randProblem} title={randProblem || undefined} onClick={makeRandom}>
                Generate
              </button>
              {randoms.length > 0 && (
                <button className="btn-ghost btn-danger" onClick={() => setRandoms([])}>
                  Clear
                </button>
              )}
            </div>
            {!randProblem && opensslFor(randFormat, Number(randSize) || 0) && (
              <div className="hint">
                The same as <code className="mono">{opensslFor(randFormat, Number(randSize) || 0)}</code>
                {randFormat === 'hex' && Number(randSize) === 32 ? ': a 256-bit key or secret.' : '.'}
              </div>
            )}
            {(randProblem || randError) && (
              <div id="rand-size-why" className="hint text-bad" role="alert">
                {randProblem || randError}
              </div>
            )}
            {randoms.length > 0 ? (
              <div className="mt-3">
                <CopyOut value={randoms.join('\n')} />
              </div>
            ) : (
              <Empty title="Nothing generated yet" hint={<>Pick a format and a size, then press <kbd>Generate</kbd>. The last 20 are kept until you leave, so you can copy them as a block.</>} />
            )}
          </>
        )}
        {sel === 'uuid' && (
          <>
            {title('uuid')}
            <div className="hint mb-2">From <code className="mono">crypto.randomUUID()</code>, the browser's cryptographically secure generator.</div>
            <div className="inline">
              <button
                className="btn-primary"
                onClick={() => {
                  const id = crypto.randomUUID();
                  setUuids((u) => [id, ...u].slice(0, 20));
                }}
              >
                Generate
              </button>
              {uuids.length > 0 && (
                <button className="btn-ghost btn-danger" onClick={() => setUuids([])}>Clear</button>
              )}
            </div>
            {uuids.length > 0 ? (
              <div className="mt-3">
                <CopyOut value={uuids.join('\n')} />
              </div>
            ) : (
              <Empty title="No UUIDs yet" hint={<>Press <kbd>Generate</kbd> for a fresh v4 UUID. The last 20 are kept so you can copy them as a block.</>} />
            )}
          </>
        )}
        </PanelBoundary>
        </div>
      </div>
      </Here.Provider>
    </div>
  );
}
