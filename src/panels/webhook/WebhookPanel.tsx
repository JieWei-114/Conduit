import { Halves } from '../../components/Fold';
import { memo, useCallback, useEffect, useRef, useState } from 'react';
import { AiReadToggle, ConnPill, Empty, LongField, PanelHead, Section, tryJson } from '../../components/ui';
import { CopyButton, OutcomeView, useCopy, type Outcome } from '../../components/AttemptLog';
import { downloadJson, fmtBytes, isSensitiveHeader, MASK, maskQuery } from '../../lib/share';
import { useArmedConfirm } from '../../hooks/useArmedConfirm';
import { forAi, PUT_BACK, REPLACED, reportAiResult, useAiHeld, useAiPrepare, type AiTag } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { openHttp } from '../../lib/nav';
import { StreamSource } from '../../lib/streams';
import { readableQuery } from '../../lib/url';

/** Whether the AI assistant may wait for and read captured calls; off unless turned on. */
const LS_AI_READ = 'conduit.webhook.aiRead.v1';
/** The saved response, kept so the receiver answers with it again after a restart (the server
 *  reads it back from the saved data at start). */
const LS_RESPONSE = 'conduit.webhook.response.v1';
/** What the receiver keeps of a body, until the list says (`bodyKeepBytes`). */
const BODY_KEEP_DEFAULT = 1024 * 1024;

interface Hit {
  id: number;
  at: string;
  method: string;
  /** as people read it: text decoded, an escaped `/`, `?`, `#` or `%` kept escaped */
  path: string;
  /** as it arrived, still %-encoded: what a rule matches and Send to HTTP sends */
  rawPath?: string;
  rawQuery: string;
  /** decoded; a repeated key appears once per value */
  query: [string, string][];
  /** in arrival order; a repeated header appears once per value */
  headers: [string, string][];
  /** headers whose value was not UTF-8; the value carries a "[not UTF-8, shown lossily]" marker */
  lossyHeaders: string[];
  body: string;
  bodyBytes: number;
  bodyTruncated: boolean;
  bodyLossy: boolean;
  /** reading the body failed part way: only what arrived before that is kept */
  bodyError?: string | null;
  /** the Content-Encoding undone to show the body (`gzip`); the cURL commands send it as it came */
  bodyEncoding?: string;
  /** why a body with a Content-Encoding is shown as it came, or only in part */
  bodyDecodeError?: string;
  source: string | null;
  response: { status: number; contentType: string; body: string; headers?: [string, string][]; delayMs?: number; rule?: string };
  /** only on a whole hit (`/api/webhook/hit`): the list and the live stream leave the cURL commands out */
  curl?: string;
  /** `curl` with credential headers and query values blanked */
  curlMasked?: string;
  /** `body` is only the first part; the whole kept body comes with the whole hit */
  bodyPreview?: boolean;
  bodyBase64?: string | null;
  bodyKeptBytes?: number | null;
  /** the inline cURL commands carry only part of the body; the full ones come from `/api/webhook/curl` */
  curlTruncated?: boolean;
}

async function curlOf(h: Hit, masked: boolean): Promise<string> {
  const j = await api(`curl?id=${h.id}&masked=${masked ? 1 : 0}`);
  return j.curl as string;
}

/** The hit whole: its kept body, base64 and cURL commands, which the list leaves out. */
async function wholeHit(h: Hit): Promise<Hit> {
  return (await api(`hit?id=${h.id}`)) as Hit;
}

/** A hit safe to paste elsewhere: credential headers and query values blanked. */
function maskedHit(h: Hit): Hit {
  const blank = (pairs: [string, string][]) => pairs.map(([k, v]): [string, string] => [k, isSensitiveHeader(k) ? MASK : v]);
  return {
    ...h,
    headers: blank(h.headers),
    query: blank(h.query),
    rawQuery: maskQuery(h.rawQuery),
    curl: h.curlMasked ?? h.curl,
    curlMasked: undefined,
    bodyBase64: undefined,
  };
}

/** One response as the form edits it: every field as typed, headers as `name: value` lines. */
interface RespForm {
  status: string;
  contentType: string;
  headers: string;
  delayMs: string;
  body: string;
}
interface RuleForm extends RespForm {
  /** keeps a rule's inputs its own while rules are added and removed */
  key: number;
  /** '' for any method */
  method: string;
  path: string;
}
interface Form extends RespForm {
  rules: RuleForm[];
}

const RESP_DEFAULTS: RespForm = { status: '200', contentType: 'application/json', headers: '', delayMs: '', body: '{"ok":true}' };
const FORM_DEFAULTS: Form = { ...RESP_DEFAULTS, rules: [] };
const METHODS = ['', 'GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'];
let ruleKey = 0;

/** `name: value` lines as pairs; a line without a colon is left out (and flagged by `respErrors`). */
function headerPairs(text: string): [string, string][] {
  return text
    .split('\n')
    .map((l) => l.trim())
    .filter((l) => l && l.includes(':'))
    .map((l) => {
      const i = l.indexOf(':');
      return [l.slice(0, i).trim(), l.slice(i + 1).trim()] as [string, string];
    });
}

function respOf(j: any): RespForm {
  return {
    status: String(j?.status ?? 200),
    contentType: String(j?.contentType ?? 'application/json'),
    headers: ((j?.headers ?? []) as [string, string][]).map(([k, v]) => `${k}: ${v}`).join('\n'),
    delayMs: j?.delayMs ? String(j.delayMs) : '',
    body: String(j?.body ?? ''),
  };
}

/** The form for a saved config, as the server answers it. */
function formOf(j: any): Form {
  return {
    ...respOf(j),
    rules: ((j?.rules ?? []) as any[]).map((r) => ({ ...respOf(r), key: ++ruleKey, method: String(r.method ?? ''), path: String(r.path ?? '') })),
  };
}

function respPayload(r: RespForm) {
  const status = r.status.trim() === '' ? 200 : Number(r.status.trim());
  return { status, contentType: r.contentType.trim(), headers: headerPairs(r.headers), delayMs: Number(r.delayMs.trim() || 0), body: r.body };
}

/** What Save sends, and what the dirty check compares. */
function payloadOf(f: Form) {
  return { ...respPayload(f), rules: f.rules.map((r) => ({ method: r.method, path: r.path.trim(), ...respPayload(r) })) };
}

/** Why a response cannot be saved as typed, field by field; the server checks again. */
function respErrors(r: RespForm): string[] {
  const out: string[] = [];
  const st = r.status.trim() === '' ? 200 : Number(r.status.trim());
  if (!Number.isInteger(st) || st < 100 || st > 599) out.push('The status must be a number from 100 to 599.');
  const d = r.delayMs.trim();
  if (d && (!/^\d+$/.test(d) || Number(d) > 60000)) out.push('The delay must be whole milliseconds from 0 to 60000.');
  if (/[\r\n]/.test(r.contentType)) out.push('The content type must be one line.');
  const bad = r.headers.split('\n').map((l) => l.trim()).filter((l) => l && !l.includes(':'));
  if (bad.length) out.push(`Each header is one line, name: value (not: ${bad[0].slice(0, 40)}).`);
  return out;
}

function formErrors(f: Form): string[] {
  return [
    ...respErrors(f),
    ...f.rules.flatMap((r, i) => [
      ...(r.path.trim().startsWith('/') ? [] : ['The path must start with /, e.g. /retry or /orders/*.']),
      ...respErrors(r),
    ].map((e) => `Rule ${i + 1}: ${e}`)),
  ];
}


type Listen = 'idle' | 'connecting' | 'live' | 'error';

/** The hits a filter finds in the whole kept bodies (the list has only the first part of each),
 *  asked of the receiver a moment after typing stops: their ids, or null while that is under way. */
function useServerMatches(fq: string, hitsVersion: number): Set<number> | null {
  const [found, setFound] = useState<{ q: string; ids: Set<number> } | null>(null);
  useEffect(() => {
    if (!fq) return;
    let live = true;
    const t = setTimeout(() => {
      api(`list?q=${encodeURIComponent(fq)}`)
        .then((r) => live && setFound({ q: fq, ids: new Set((r.captured ?? []).map((h: Hit) => h.id)) }))
        .catch(() => live && setFound({ q: fq, ids: new Set() }));
    }, 250);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [fq, hitsVersion]);
  return found && found.q === fq ? found.ids : null;
}

/** The JSON a webhook endpoint answered, or why it could not be had. */
async function api(path: string, init?: RequestInit): Promise<any> {
  let r: Response;
  try {
    r = await fetch(`/api/webhook/${path}`, init);
  } catch (e) {
    throw new Error(`could not reach conduit's backend: ${(e as Error).message || e}`);
  }
  const text = await r.text().catch(() => '');
  let j: any;
  try {
    j = JSON.parse(text);
  } catch {
    throw new Error(`conduit's backend answered ${r.status} ${r.statusText}${text ? `: ${text.slice(0, 200)}` : ''}`);
  }
  if (!r.ok || j?.ok === false) throw new Error(j?.error || `conduit's backend answered ${r.status}`);
  return j;
}

export default function WebhookPanel() {
  const [hits, setHits] = useState<Hit[]>([]);
  const [filter, setFilter] = useState('');
  const [listen, setListen] = useState<{ s: Listen; outcome?: Outcome }>({ s: 'idle' });
  const [expanded, setExpanded] = useState<number | null>(null);
  const [resp, setResp] = useState<Form>(FORM_DEFAULTS);
  // the response as the receiver has it: what callers get until Save
  const [saved, setSaved] = useState<Form>(FORM_DEFAULTS);
  const [saveOutcome, setSaveOutcome] = useState<Outcome | null>(null);
  const [saving, setSaving] = useState(false);
  // a response the assistant filled in: reported once the user saves it
  const [aiTag, setAiTag] = useState<AiTag | null>(null);
  // the form as it was before the assistant filled it, for the user to put back
  const [before, setBefore] = useState<Form | null>(null);
  useAiHeld('webhook', [aiTag], () => setAiTag(null));
  useAiPrepare(
    'webhook',
    (tag, d: { status?: number | null; contentType?: string | null; body?: string | null; headers?: [string, string][] | null; delayMs?: number | null }) => {
      if (aiTag) reportAiResult(aiTag, REPLACED);
      else setBefore(resp);
      setResp((r) => ({
        ...r,
        status: d.status != null ? String(d.status) : r.status,
        contentType: d.contentType ?? r.contentType,
        headers: d.headers ? d.headers.map(([k, v]) => `${k}: ${v}`).join('\n') : r.headers,
        delayMs: d.delayMs != null ? String(d.delayMs) : r.delayMs,
        body: d.body ?? r.body,
      }));
      setSaveOutcome(null);
      setAiTag(tag);
    },
  );
  const [loadErr, setLoadErr] = useState('');
  const [dropped, setDropped] = useState(0);
  // the outcome of the last list action (reload, clear) that failed
  const [listOutcome, setListOutcome] = useState<Outcome | null>(null);
  const [bodyKeep, setBodyKeep] = useState(BODY_KEEP_DEFAULT);
  const esRef = useRef<StreamSource | null>(null);
  const savedTimer = useRef<ReturnType<typeof setTimeout>>();
  const clear = useArmedConfirm();

  // Callers send to the receiver port, the one part of Conduit meant to be reached from elsewhere.
  const [receiver, setReceiver] = useState<{ port?: number; error?: string }>({});
  useEffect(() => {
    api('receiver')
      .then((r) => setReceiver({ port: r.port }))
      .catch((e) => setReceiver({ error: (e as Error).message }));
  }, []);
  const captureUrl = receiver.port ? `http://localhost:${receiver.port}/api/webhook/in/` : '';
  // where Send to HTTP points a call until the user changes it: the receiver itself, never the Host
  // the caller named (which anyone reaching the receiver chooses)
  // ('' until the receiver says its port: Send to HTTP waits for it rather than point at port 80)
  const receiverOrigin = receiver.port ? `http://localhost:${receiver.port}` : '';

  const loadList = useCallback(async () => {
    const r = await api('list');
    if (r.bodyKeepBytes) setBodyKeep(r.bodyKeepBytes);
    setHits((r.captured ?? []).slice(0, 200));
  }, []);

  const stop = () => {
    esRef.current?.close();
    esRef.current = null;
    setListen({ s: 'idle' });
  };

  // Capture always runs in Conduit; this only streams new calls into the list as they arrive.
  const goLive = () => {
    if (esRef.current) return;
    setDropped(0);
    const es = new StreamSource('/api/webhook/stream');
    // live only once the server says so: a stream that never opens is not listening
    es.addEventListener('ready', () => {
      setListen({ s: 'live' });
      // calls that came while the stream was off (paused, or before it opened)
      loadList().catch(() => {});
    });
    es.addEventListener('hit', (e) => {
      let rec: Hit;
      try {
        rec = JSON.parse((e as MessageEvent).data) as Hit;
      } catch {
        return; // drop a malformed frame, keep the stream
      }
      setHits((h) => [rec, ...h.filter((x) => x.id !== rec.id)].slice(0, 200));
    });
    es.addEventListener('lagged', (e) => {
      let n = 0;
      try {
        n = Number(JSON.parse((e as MessageEvent).data).dropped) || 0;
      } catch {
        /* count unknown */
      }
      setDropped((d) => d + n);
    });
    es.addEventListener('error', () => {
      es.close();
      if (esRef.current === es) esRef.current = null;
      setListen({
        s: 'error',
        outcome: { ok: false, text: 'Live updates stopped: the stream from conduit closed. Calls are still captured; press Resume or Reload.' },
      });
    });
    esRef.current = es;
    setListen({ s: 'connecting' });
  };

  // past calls and the saved response on mount, then live updates
  useEffect(() => {
    const errs: string[] = [];
    Promise.all([
      loadList().catch((e) => errs.push(`Past hits did not load: ${e.message}`)),
      api('config')
        .then((r) => {
          const f = formOf(r);
          setResp(f);
          setSaved(f);
        })
        .catch((e) => errs.push(`The saved response did not load (the form shows defaults): ${e.message}`)),
    ]).then(() => setLoadErr(errs.join('\n')));
    goLive();
    return () => {
      clearTimeout(savedTimer.current);
      esRef.current?.close();
      esRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loadList]);

  const showSaved = (o: Outcome) => {
    setSaveOutcome(o);
    clearTimeout(savedTimer.current);
    if (o.ok) savedTimer.current = setTimeout(() => setSaveOutcome(null), 1500);
  };

  const errors = formErrors(resp);
  const dirty = JSON.stringify(payloadOf(resp)) !== JSON.stringify(payloadOf(saved));

  const saveResp = async () => {
    if (errors.length || saving) return;
    setSaving(true);
    try {
      const r = await api('config', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payloadOf(resp)),
      });
      const f = formOf(r);
      setResp(f);
      setSaved(f);
      // kept with the rest of the saved data, so the receiver answers with it after a restart
      localStorage.setItem(LS_RESPONSE, JSON.stringify(payloadOf(f)));
      showSaved({ ok: true, text: 'Saved' });
      // live: a save after one that failed replaces that answer (the response is one, the last saved holds)
      if (aiTag) {
        const body = forAi(String(r.body ?? ''));
        reportAiResult(
          aiTag,
          { saved: true, status: r.status, contentType: r.contentType, headers: r.headers?.length ? r.headers : undefined, delayMs: r.delayMs || undefined, body: body.text, cut: body.cut || undefined },
          true,
        );
        setAiTag(null);
      }
    } catch (e) {
      showSaved({ ok: false, text: `Not saved: ${(e as Error).message}` });
      if (aiTag) reportAiResult(aiTag, { saved: false, error: (e as Error).message }, true);
    } finally {
      setSaving(false);
    }
  };

  const clearAll = async () => {
    clear.disarm();
    try {
      await api('clear', { method: 'POST' });
      setHits([]);
      setExpanded(null);
      setListOutcome(null);
    } catch (e) {
      setListOutcome({ ok: false, text: `Not cleared: ${(e as Error).message}` });
    }
  };

  const reload = () =>
    loadList().then(
      () => {
        setDropped(0);
        setListOutcome(null);
      },
      (e) => setListOutcome({ ok: false, text: `Not reloaded: ${(e as Error).message}` }),
    );

  const fq = filter.trim().toLowerCase();
  // the list holds only the first part of a long body: the receiver searches the whole of it
  const deep = useServerMatches(fq, hits[0]?.id ?? -1);
  const shown = fq
    ? hits.filter(
        (h) =>
          deep?.has(h.id) ||
          h.path.toLowerCase().includes(fq) ||
          h.method.toLowerCase().includes(fq) ||
          h.body.toLowerCase().includes(fq) ||
          h.rawQuery.toLowerCase().includes(fq) ||
          h.headers.some(([k, v]) => `${k}: ${v}`.toLowerCase().includes(fq)),
      )
    : hits;

  const toggleHit = useCallback((id: number) => setExpanded((e) => (e === id ? null : id)), []);
  const curlExample = `curl -X POST ${captureUrl}hello -H 'content-type: application/json' -d '{"hi":1}'`;
  const live = listen.s === 'live';
  // whether the AI assistant may wait for and read captured calls
  const [aiRead, setAiReadState] = useState(() => localStorage.getItem(LS_AI_READ) === 'true');
  const setAiRead = (on: boolean) => {
    setAiReadState(on);
    localStorage.setItem(LS_AI_READ, on ? 'true' : 'false');
  };
  const setRule = (key: number, patch: Partial<RuleForm>) =>
    setResp((f) => ({ ...f, rules: f.rules.map((r) => (r.key === key ? { ...r, ...patch } : r)) }));

  return (
    <Halves>
      <div className="left">
        <PanelHead
          title="Webhook"
          badge="inbound capture"
          tagline="Give a service this URL as its callback, and every request it sends shows up on the right."
        />

        <Section title="Capture URL" flush>
          <div className="row row-tight">
            <LongField url className="grow" readOnly value={captureUrl} spellCheck={false} aria-label="Capture URL" onFocus={(e) => e.target.select()} />
            <CopyButton text={captureUrl} label="Copy URL" title="Copy the capture URL" />
          </div>
          {receiver.error && <div className="error">The webhook receiver is not listening: {receiver.error}</div>}
          <div className="hint">
            Any method and any sub-path is captured, e.g. <code>{captureUrl || 'http://localhost:<port>/api/webhook/in/'}payment/callback</code>.
            Every call is captured while Conduit runs, whether this panel is open or not.
          </div>
          <div className="hint">
            For a caller on another machine, point a tunnel (ngrok, cloudflared) at this port{receiver.port ? ` (${receiver.port})` : ''}, never
            at Conduit's own, and give the caller the tunnel's URL. Bodies over {fmtBytes(bodyKeep)} are kept in part.
          </div>
          <div className="inline mt-3">
            <span className="hint m-0">Live updates</span>
            <ConnPill
              state={listen.s}
              text={live ? 'Live' : listen.s === 'connecting' ? 'Connecting…' : listen.s === 'error' ? 'Stopped' : 'Paused'}
            />
            {live || listen.s === 'connecting' ? (
              <button className="btn-ghost btn-sm" onClick={stop} title="Stop adding new calls to the list; they are still captured">
                Pause
              </button>
            ) : (
              <button className="btn-secondary btn-sm" onClick={goLive} title="Add new calls to the list as they arrive">
                Resume
              </button>
            )}
            <button className="btn-ghost btn-sm" onClick={reload} title="Load every captured call again">
              Reload
            </button>
          </div>
          {listen.s === 'error' && <OutcomeView o={listen.outcome} secrets={[]} />}
          {dropped > 0 && (
            <div className="error">
              {dropped} hit{dropped === 1 ? '' : 's'} missed by the live list because it fell behind; Reload shows them.
            </div>
          )}
          <AiReadToggle name="the webhook captures" checked={aiRead} onChange={setAiRead} offHint="The assistant cannot wait for or read calls here. A response it prepares you save." />
          {loadErr && <div className="error" style={{ whiteSpace: 'pre-wrap' }}>{loadErr}</div>}
        </Section>

        <Section title="Canned response" hint="What every captured request gets back, unless a rule below picks another. Kept across restarts.">
          {aiTag && (
            <AiNote
              tag={aiTag}
              putBack={
                before
                  ? {
                      label: 'Put back my response',
                      onClick: () => {
                        setResp(before);
                        reportAiResult(aiTag, PUT_BACK);
                        setAiTag(null);
                        setBefore(null);
                      },
                    }
                  : null
              }
            >
              Check it, then Save response.
            </AiNote>
          )}
          <RespFields id="wh" r={resp} onChange={(patch) => setResp((f) => ({ ...f, ...patch }))} />

          <div className="subhead mt-3">
            Rules <span className="count">({resp.rules.length})</span>
          </div>
          <div className="hint m-0">
            A different response for some calls, e.g. 500 on <code>POST /retry</code>. The first rule that matches answers; a path ending in{' '}
            <code>*</code> matches everything under it.
          </div>
          {resp.rules.map((r, i) => (
            <div key={r.key} className="wh-rule">
              <div className="conn-row mt-0">
                <div className="w-sm">
                  <label className="field-first" htmlFor={`wh-rule-${r.key}-method`}>Method</label>
                  <select id={`wh-rule-${r.key}-method`} value={r.method} onChange={(e) => setRule(r.key, { method: e.target.value })}>
                    {METHODS.map((m) => (
                      <option key={m} value={m}>
                        {m || 'Any'}
                      </option>
                    ))}
                  </select>
                </div>
                <div className="grow">
                  <label className="field-first" htmlFor={`wh-rule-${r.key}-path`}>Path</label>
                  <input
                    id={`wh-rule-${r.key}-path`}
                    value={r.path}
                    spellCheck={false}
                    placeholder="/retry  or  /orders/*"
                    onChange={(e) => setRule(r.key, { path: e.target.value })}
                  />
                </div>
                <button
                  className="btn-ghost btn-sm btn-danger"
                  title={`Remove rule ${i + 1}`}
                  onClick={() => setResp((f) => ({ ...f, rules: f.rules.filter((x) => x.key !== r.key) }))}
                >
                  Remove
                </button>
              </div>
              <RespFields id={`wh-rule-${r.key}`} r={r} onChange={(patch) => setRule(r.key, patch)} />
            </div>
          ))}
          <button
            className="btn-ghost btn-sm mt-2"
            onClick={() => setResp((f) => ({ ...f, rules: [...f.rules, { ...RESP_DEFAULTS, status: '500', body: '', key: ++ruleKey, method: 'POST', path: '/' }] }))}
          >
            Add rule
          </button>

          <div className="inline mt-3">
            <button className={dirty ? 'btn-primary' : 'btn-secondary'} disabled={errors.length > 0 || saving} onClick={saveResp}>
              {saving ? 'Saving…' : 'Save response'}
            </button>
            {dirty && !errors.length && (
              <span className="hint m-0 text-warn">Changed, not saved: callers still get the saved response.</span>
            )}
            {dirty && (
              <button className="btn-ghost btn-sm" onClick={() => setResp(saved)} title="Put the form back to the saved response">
                Undo changes
              </button>
            )}
          </div>
          {errors.map((e) => (
            <div key={e} className="error">
              {e}
            </div>
          ))}
          <OutcomeView o={saveOutcome} secrets={[]} />
        </Section>
      </div>

      <div className="right">
        {hits.length > 0 && (
          <div className="feed-head mt-0">
            <span className="count">
              {fq ? `${shown.length} / ${hits.length}` : hits.length} hit{hits.length === 1 && !fq ? '' : 's'}
            </span>
            <input
              className="grow"
              placeholder="Filter path, method, query, body or headers"
              aria-label="Filter hits"
              value={filter}
              spellCheck={false}
              onChange={(e) => setFilter(e.target.value)}
            />
            <button
              className="btn-ghost btn-sm"
              title="Save every captured request, newest first, as JSON, with credential headers and query values masked"
              onClick={async () => {
                try {
                  // whole bodies, not the list's first part of each
                  const whole = await Promise.all(hits.map((h) => (h.bodyPreview ? wholeHit(h).catch(() => h) : h)));
                  downloadJson('webhook', 'hits', whole.map(maskedHit));
                } catch (e) {
                  setListOutcome({ ok: false, text: `Not exported: ${(e as Error).message}` });
                }
              }}
            >
              Export JSON
            </button>
            <button
              className="btn-ghost btn-sm btn-danger"
              title="Discard every captured request, here and in conduit"
              onClick={() => (clear.isArmed('all') ? clearAll() : clear.arm('all'))}
              onMouseLeave={clear.disarm}
              onBlur={clear.disarm}
            >
              {clear.showsArmed('all') ? `Confirm: clear ${hits.length}` : 'Clear'}
            </button>
          </div>
        )}
        <OutcomeView o={listOutcome} secrets={[]} />
        {hits.length === 0 && (
          <Empty
            title="No hits yet"
            hint={
              <>
                Send a request to the capture URL to see it here, for example:
                <br />
                <code>{curlExample}</code>
              </>
            }
          >
            <CopyButton text={curlExample} label="Copy command" />
          </Empty>
        )}
        {hits.length > 0 && (
          <div className="feed">
            {shown.map((h) => (
              <HitRow key={h.id} h={h} keep={bodyKeep} open={expanded === h.id} onToggle={toggleHit} receiverOrigin={receiverOrigin} />
            ))}
          </div>
        )}
      </div>
    </Halves>
  );
}

/** The fields of one response: the default one, or a rule's. */
function RespFields({ id, r, onChange }: { id: string; r: RespForm; onChange: (patch: Partial<RespForm>) => void }) {
  return (
    <>
      <div className="conn-row mt-2">
        <div className="w-xs">
          <label className="field-first" htmlFor={`${id}-status`}>Status</label>
          <input id={`${id}-status`} value={r.status} placeholder="200" inputMode="numeric" onChange={(e) => onChange({ status: e.target.value })} />
        </div>
        <div className="grow">
          <label className="field-first" htmlFor={`${id}-ct`}>Content type</label>
          <LongField
            id={`${id}-ct`}
            value={r.contentType}
            spellCheck={false}
            placeholder="application/json"
            aria-label="Content type"
            onChange={(v) => onChange({ contentType: v })}
          />
        </div>
        <div className="w-xs">
          <label className="field-first" htmlFor={`${id}-delay`}>Delay (ms)</label>
          <input
            id={`${id}-delay`}
            value={r.delayMs}
            placeholder="0"
            inputMode="numeric"
            title="Wait this long before answering, to try the caller's timeout (at most 60000)"
            onChange={(e) => onChange({ delayMs: e.target.value })}
          />
        </div>
      </div>
      <label htmlFor={`${id}-headers`}>Response headers</label>
      <textarea
        id={`${id}-headers`}
        rows={2}
        value={r.headers}
        spellCheck={false}
        placeholder={'access-control-allow-origin: *\nretry-after: 5'}
        onChange={(e) => onChange({ headers: e.target.value })}
      />
      <label htmlFor={`${id}-body`}>Response body</label>
      <textarea id={`${id}-body`} rows={6} value={r.body} spellCheck={false} placeholder='{"ok":true}' onChange={(e) => onChange({ body: e.target.value })} />
    </>
  );
}

/** The copies a captured call offers, behind one button. */
function CopyMenu({ h }: { h: Hit }) {
  const [open, setOpen] = useState(false);
  const [copied, copy] = useCopy();
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: Event) => {
      if (!ref.current?.contains(e.target as Node)) setOpen(false);
    };
    const esc = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false);
    document.addEventListener('mousedown', away);
    document.addEventListener('keydown', esc);
    return () => {
      document.removeEventListener('mousedown', away);
      document.removeEventListener('keydown', esc);
    };
  }, [open]);
  const items: [string, string, () => Promise<string>][] = [
    ['Body', 'The whole kept body as text', async () => (h.bodyPreview ? (await wholeHit(h)).body : h.body)],
    ['As JSON', 'The whole captured request and the response sent, as JSON, with credential headers and query values masked', async () => JSON.stringify(maskedHit(await wholeHit(h)), null, 2)],
    ['As cURL', 'A cURL command that sends this request again, with credential headers and query values masked', () => curlOf(h, true)],
    ['cURL with secrets', 'The cURL command exactly as received, credentials included', () => curlOf(h, false)],
  ];
  return (
    <div className="menu-wrap" ref={ref}>
      <button className={`btn-ghost btn-sm ${open ? 'btn-on' : ''}`} aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        {copied ?? 'Copy ▾'}
      </button>
      {open && (
        <div className="menu-pop" role="menu" aria-label="Copy this call">
          {items.map(([label, title, text]) => (
            <button
              key={label}
              type="button"
              role="menuitem"
              title={title}
              disabled={label === 'Body' && !h.body}
              onClick={() => {
                setOpen(false);
                copy(text());
              }}
            >
              {label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

/** A captured call as the HTTP panel opens it, every value as it came: the authorization in its
 *  auth (never kept on disk), the rest in its headers, sent to `origin` (the receiver) until the
 *  user points it at the service it is meant for. */
async function sendToHttp(h: Hit, origin: string): Promise<void> {
  const w = h.bodyPreview || h.bodyLossy ? await wholeHit(h) : h;
  // the body goes on decoded, so its Content-Encoding is not claimed for it any more
  const skip = new Set(['host', 'content-length', 'transfer-encoding', 'connection', ...(w.bodyEncoding ? ['content-encoding'] : [])]);
  let authorization: string | undefined;
  const lines: string[] = [];
  // every value as it came, credentials included (never the mask): the tab sends what the caller
  // sent; the data file never holds them, the store moving every credential-named value (the
  // shared list in src/lib/credential-names.json) into the Keychain
  for (const [k, v] of w.headers) {
    const name = k.toLowerCase();
    if (skip.has(name)) continue;
    if (name === 'authorization') authorization = v;
    else lines.push(`${k}: ${v}`);
  }
  // the path and query exactly as they arrived (still encoded): decoding and encoding again would
  // turn an escaped `?` into a query and double a `%`
  openHttp({
    method: w.method,
    url: `${origin}${w.rawPath ?? encodeURI(w.path)}${w.rawQuery ? `?${w.rawQuery}` : ''}`,
    headers: lines.join('\n'),
    authorization,
    body: w.bodyLossy ? '' : w.body,
    placeholderOrigin: origin,
  });
}


/** A value shown in a hit's card: a long one (a 5000-character token) cut, with its length. */
const CLIP = 160;
function clip(v: string, whole: boolean): string {
  return whole || v.length <= CLIP ? v : `${v.slice(0, CLIP)}… (${v.length} characters)`;
}

const HitRow = memo(function HitRow({
  h,
  keep,
  open,
  onToggle,
  receiverOrigin,
}: {
  h: Hit;
  /** bytes of a body the receiver keeps */
  keep: number;
  open: boolean;
  onToggle: (id: number) => void;
  /** where Send to HTTP points the call (the receiver), for the user to change */
  receiverOrigin: string;
}) {
  // credentials stay masked until asked for, one call at a time
  const [reveal, setReveal] = useState(false);
  // long query values and headers are cut on the card until asked for
  const [full, setFull] = useState(false);
  const long = h.rawQuery.length > CLIP || h.query.some(([, v]) => v.length > CLIP) || h.headers.some(([, v]) => v.length > CLIP);
  // the whole kept body, fetched when asked for (the list carries the first part)
  const [whole, setWhole] = useState<Hit | null>(null);
  const [wholeErr, setWholeErr] = useState('');
  const [sendErr, setSendErr] = useState('');
  const shownHit = whole ?? h;
  const pretty = shownHit.bodyTruncated || shownHit.bodyLossy || (shownHit.bodyPreview && !whole) ? null : tryJson(shownHit.body);
  const hidden = h.headers.some(([k]) => isSensitiveHeader(k)) || h.query.some(([k]) => isSensitiveHeader(k));
  // shown decoded, as the path is (`name=张`, not `name=%E5%BC%A0`); the cURL keeps it encoded
  const query = readableQuery(reveal ? h.rawQuery : maskQuery(h.rawQuery));
  const meta = [
    h.source ? `from ${h.source}` : null,
    `body ${fmtBytes(h.bodyBytes)}`,
    `answered ${h.response.status}${h.response.rule ? ` (rule ${h.response.rule})` : ''}${h.response.delayMs ? ` after ${h.response.delayMs} ms` : ''}`,
  ]
    .filter(Boolean)
    .join(' · ');
  const loadWhole = () =>
    wholeHit(h).then(
      (w) => {
        setWhole(w);
        setWholeErr('');
      },
      (e) => setWholeErr(`The whole body did not load: ${(e as Error).message}`),
    );
  return (
    <div className="feed-item">
      <div className="feed-top">
        <span className="feed-ch">
          <b>{h.method}</b> {h.path}
          {h.rawQuery ? <span className="faint">?{clip(query, full)}</span> : null}
        </span>
        <span className="feed-time">{new Date(h.at).toLocaleTimeString()}</span>
      </div>
      <div className="feed-props">{meta}</div>
      {h.query.length > 0 && (
        <div className="feed-props">
          query {h.query.map(([k, v]) => `${k}=${!reveal && isSensitiveHeader(k) ? MASK : clip(JSON.stringify(v), full)}`).join('  ')}
        </div>
      )}
      {h.bodyError && <div className="error">Body incomplete: {h.bodyError}</div>}
      {h.bodyEncoding && (
        <div className="feed-props">
          Sent {h.bodyEncoding}-compressed: shown decoded; the copied cURL sends the compressed bytes as they came.
        </div>
      )}
      {h.bodyDecodeError && <div className="feed-props text-warn">{h.bodyDecodeError}</div>}
      {(h.bodyTruncated || h.bodyLossy || h.bodyError) && (
        <div className="feed-props">
          {h.bodyTruncated &&
            `Truncated: only the first ${fmtBytes(h.bodyKeptBytes ?? keep)} of ${fmtBytes(h.bodyBytes)} were kept. `}
          {h.bodyLossy && 'The body is binary, not UTF-8 text. '}
          The copied cURL replays what is kept, not the original bytes.
        </div>
      )}
      {open && (
        <>
          <div className="feed-msg faint">
            {h.headers.map(([k, v], i) => (
              <div key={i}>
                {k}: {!reveal && isSensitiveHeader(k) ? MASK : clip(v, full)}
              </div>
            ))}
          </div>
          <div className="feed-props">
            response sent: {h.response.status} · {h.response.contentType}
            {h.response.headers?.map(([k, v]) => ` · ${k}: ${v}`).join('')}
          </div>
          {h.response.body && <div className="feed-msg faint">{h.response.body}</div>}
        </>
      )}
      {shownHit.body &&
        (h.bodyLossy ? (
          <BinaryBody h={h} />
        ) : (
          <div className="feed-msg">{pretty ?? shownHit.body}</div>
        ))}
      {h.bodyPreview && !whole && !h.bodyLossy && (
        <div className="feed-props">
          Showing the first {fmtBytes(h.body.length)} of the body.{' '}
          <button className="btn-ghost btn-sm" onClick={loadWhole}>
            Show all
          </button>
        </div>
      )}
      {wholeErr && <div className="error">{wholeErr}</div>}
      {sendErr && <div className="error">{sendErr}</div>}
      <div className="feed-actions">
        <button className={`btn-ghost btn-sm ${open ? 'btn-on' : ''}`} aria-pressed={open} onClick={() => onToggle(h.id)} title="Headers and the response sent">
          Details
        </button>
        {hidden && (
          <button
            className={`btn-ghost btn-sm ${reveal ? 'btn-on' : ''}`}
            aria-pressed={reveal}
            onClick={() => setReveal((r) => !r)}
            title="Show the credential headers and query values of this call, which are masked by default"
          >
            {reveal ? 'Hide secrets' : 'Show secrets'}
          </button>
        )}
        {long && (
          <button className={`btn-ghost btn-sm ${full ? 'btn-on' : ''}`} aria-pressed={full} onClick={() => setFull((f) => !f)} title="Long query values and headers are cut on the card">
            {full ? 'Shorten' : 'Show long values'}
          </button>
        )}
        <CopyMenu h={h} />
        <button
          className="btn-ghost btn-sm"
          disabled={!receiverOrigin}
          title={
            receiverOrigin
              ? "Open this call in a new HTTP tab, to send it on to a local service: change the URL's host to that service first"
              : "Waiting for the webhook receiver's port"
          }
          onClick={() => sendToHttp(h, receiverOrigin).then(() => setSendErr(''), (e) => setSendErr(`Not opened: ${(e as Error).message}`))}
        >
          Send to HTTP
        </button>
      </div>
    </div>
  );
});

const PREVIEW_BYTES = 4096;

function b64ToBytes(b64: string): Uint8Array {
  try {
    const bin = atob(b64);
    return Uint8Array.from(bin, (c) => c.charCodeAt(0));
  } catch {
    return new Uint8Array();
  }
}

function hexDump(bytes: Uint8Array): string {
  const lines: string[] = [];
  for (let i = 0; i < bytes.length; i += 16) {
    const row = bytes.subarray(i, i + 16);
    const hex = Array.from(row, (b) => b.toString(16).padStart(2, '0')).join(' ');
    const txt = Array.from(row, (b) => (b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : '.')).join('');
    lines.push(`${i.toString(16).padStart(8, '0')}  ${hex.padEnd(47)}  ${txt}`);
  }
  return lines.join('\n');
}

function BinaryBody({ h }: { h: Hit }) {
  const [view, setView] = useState<'hex' | 'base64' | 'text'>('hex');
  // the list leaves the bytes out; they come with the whole hit, when asked for
  const [b64, setB64] = useState<string | null>(h.bodyBase64 ?? null);
  const [err, setErr] = useState('');
  const bytes = b64 ? b64ToBytes(b64) : null;
  const preview = bytes ? bytes.subarray(0, PREVIEW_BYTES) : null;
  const shown =
    view === 'text' || !preview
      ? h.body
      : view === 'hex'
        ? hexDump(preview)
        : btoa(String.fromCharCode(...preview));
  const views = ['hex', 'base64', 'text'] as const;
  const load = () =>
    wholeHit(h).then(
      (w) => (w.bodyBase64 ? setB64(w.bodyBase64) : setErr('The bytes are no longer kept.')),
      (e) => setErr(`The bytes did not load: ${(e as Error).message}`),
    );
  return (
    <div className="mt-1">
      <div className="inline">
        <span className="feed-props m-0">
          binary body · {fmtBytes(h.bodyBytes)}
          {bytes && bytes.length > PREVIEW_BYTES ? ` · first ${fmtBytes(PREVIEW_BYTES)} shown` : ''}
        </span>
        {bytes ? (
          <div className="seg seg-sm" role="group" aria-label="Body view">
            {views.map((v) => (
              <button
                type="button"
                key={v}
                className={view === v ? 'on' : ''}
                aria-pressed={view === v}
                title={v === 'text' ? 'As text, with bytes that are not UTF-8 replaced' : undefined}
                onClick={() => setView(v)}
              >
                {v}
              </button>
            ))}
          </div>
        ) : (
          <button className="btn-ghost btn-sm" onClick={load}>
            Show bytes
          </button>
        )}
      </div>
      {err && <div className="error">{err}</div>}
      {bytes && <div className="feed-msg mono">{shown}</div>}
    </div>
  );
}
