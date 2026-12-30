import { NavTop } from '../../components/Fold';
import { useFold } from '../../lib/folds';
import { Here, Icon, toneOf } from '../../components/Icon';
import { useEffect, useRef, useState } from 'react';
import { PUT_BACK, REPLACED, reportAiResult, useAiHeld, useAiPrepare, type AiTag } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { Empty, LongField, PanelHead, useActiveInView } from '../../components/ui';
import { OutcomeView, type Outcome } from '../../components/AttemptLog';
import { downloadJson } from '../../lib/share';
import { plural } from '../../lib/text';
import { splitTarget } from './hostInput';
import { SavedBar, loadJson, useSavedSources } from '../../components/SavedSources';
import { useFlash } from '../../hooks/useFlash';
import { healthRows, isHttpUrl } from './healthRows';
import { onOpenItem } from '../../lib/nav';
import { activeEnv, maskSecrets, NO_REQUEST_VARS, resolve, useEnvs } from '../../lib/vars';

const LS = 'conduit.diag.v1';
/** Health boards saved by name: a set of URLs per environment. */
const LS_BOARDS = 'conduit.diag.boards.v1';
const DAY = 86400;

/** A diag call's JSON answer; a failure to reach conduit itself, or an answer that is not JSON,
 *  comes back as `{ ok: false, error }` too, so every check shows why it has no result. */
async function post(path: string, body: unknown): Promise<any> {
  let r: Response;
  try {
    r = await fetch(`/api/diag/${path}`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
  } catch (e) {
    return { ok: false, error: `could not reach conduit's backend: ${(e as Error).message || e}` };
  }
  const text = await r.text().catch(() => '');
  try {
    return JSON.parse(text);
  } catch {
    return { ok: false, error: `conduit's backend answered ${r.status} ${r.statusText}${text ? `: ${text.slice(0, 300)}` : ''}` };
  }
}

type Tool = 'tcp' | 'tls' | 'dns' | 'health';
const NAV: { id: Tool; label: string; desc: string }[] = [
  { id: 'tcp', label: 'TCP port', desc: 'Open a TCP connection to a host and port to prove the path is reachable.' },
  { id: 'tls', label: 'TLS certificate', desc: 'Read the certificate a host serves: subject, issuer, expiry and chain trust.' },
  { id: 'dns', label: 'DNS lookup', desc: 'Resolve a hostname to its A, AAAA, CNAME and MX records.' },
  { id: 'health', label: 'Health board', desc: 'Poll a list of HTTP endpoints and show each status code and response time.' },
];

/** A check's answer as the outcome every panel shows: `okText` when it passed, the failure
 *  (with its detail and log) when it did not. */
function outcomeOf(r: any, passed: boolean, okText: string): Outcome {
  if (r?.busy) return { ok: false, busy: true, text: 'Checking…' };
  if (passed) return { ok: true, text: okText, ms: r.ms, log: r.log ?? null };
  return { ok: false, text: r?.error || 'Unknown error', ms: r?.ms, detail: r?.detail ?? null, log: r?.log ?? null };
}

/** The health board's reading of one ping: a 3xx is a redirect, shown apart from healthy. */
function healthOf(r: any): 'healthy' | 'redirect' | 'unhealthy' | 'error' {
  if (!r?.ok) return 'error';
  const v = r.verdict ?? (r.status >= 300 && r.status < 400 ? 'redirect' : r.status < 300 ? 'healthy' : 'unhealthy');
  return v;
}

/** How long `seconds` is in words, rounded down: "3 days", "1 day", "5 hours", "less than an hour". */
function howLong(seconds: number): string {
  const s = Math.abs(seconds);
  if (s >= DAY) return plural(Math.floor(s / DAY), 'day');
  if (s >= 3600) return plural(Math.floor(s / 3600), 'hour');
  return 'less than an hour';
}

/** A certificate date in UTC, and how far it is from now: the server's own count for the expiry
 *  (`secondsLeft`), so this row and the verdict above it never disagree by a day. */
function certDate(iso: unknown, text: unknown, secondsFromNow?: number): string {
  const raw = typeof iso === 'string' && iso ? iso : typeof text === 'string' ? text : '';
  if (!raw) return '-';
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return raw;
  const left = secondsFromNow ?? Math.round((d.getTime() - Date.now()) / 1000);
  const rel = left >= 0 ? `in ${howLong(left)}` : `${howLong(left)} ago`;
  return `${d.toISOString().slice(0, 16).replace('T', ' ')} UTC (${rel})`;
}

// Renewal automation usually runs at 30 days left; under 14 it will not happen on its own.
// Judged by the seconds left and the server's `expired`: a day count alone reads a certificate
// with 10 hours left the same as one 10 hours past.
function ExpiryVerdict({ expired, secondsLeft }: { expired: boolean; secondsLeft: number }) {
  const days = Math.floor(secondsLeft / DAY);
  if (expired)
    return (
      <>
        <div className="status bad">Failed · certificate expired {howLong(secondsLeft)} ago</div>
        <div className="hint mb-3">Every client verifying this chain is already refusing the connection. Reissue and redeploy the certificate, then re-run this check.</div>
      </>
    );
  if (days < 14)
    return (
      <>
        <div className="status bad">Failed · expires in {howLong(secondsLeft)}</div>
        <div className="hint mb-3">
          Automatic renewal has not run and is unlikely to. Renew by hand now: clients start refusing the connection the moment it expires, with no
          warning of their own.
        </div>
      </>
    );
  if (days < 30)
    return (
      <>
        <div className="status warn">Warning · expires in {plural(days, 'day')}</div>
        <div className="hint mb-3">Still valid, and nothing is broken yet. Renewal is usually scheduled at 30 days remaining, so check why the renewal job has not fired.</div>
      </>
    );
  return <div className="status ok">Passed · valid for another {plural(days, 'day')}</div>;
}

/** Whether a TLS answer passes as the panel judges it: the certificate read, trusted by public
 *  clients or by this Mac, and at least 14 days from expiry. */
function tlsPassed(r: any): boolean {
  return !!r?.ok && (r.authorized || r.osTrusted) && !r.expired && (r.secondsLeft ?? 0) >= 14 * DAY;
}

/** A check's answer as the assistant reads it: `passed` in one field for every check, and why it
 *  failed (its message and hints), without the attempt's record and probe detail: those name
 *  hosts and addresses, and cost tokens it has no use for. */
function forAssistant(r: any, passed: boolean): any {
  if (!r || typeof r !== 'object') return r;
  const { log: _log, detail, ...rest } = r;
  const out: any = { ...rest, passed };
  if (detail?.message && detail.message !== r.error) out.message = detail.message;
  if (Array.isArray(detail?.hints) && detail.hints.length) out.hints = detail.hints;
  return out;
}


interface Persisted {
  tcpHost: string;
  tcpPort: string;
  tlsHost: string;
  tlsPort: string;
  dnsHost: string;
  urls: string;
}
const DEF: Persisted = { tcpHost: '', tcpPort: '', tlsHost: '', tlsPort: '443', dnsHost: '', urls: '' };

const TONE = Object.fromEntries(NAV.map((n) => [n.id, toneOf('Network checks')]));
const HERE = Object.fromEntries(NAV.map((n) => [n.id, { icon: n.id, tone: TONE[n.id] }]));

export default function DiagPanel() {
  const [sel, setSel] = useState<Tool>('tcp');
  const navlist = useActiveInView(sel);
  const [fold] = useFold('diag.nav');
  const [f, setF] = useState<Persisted>(() => ({ ...DEF, ...loadJson(LS, {}) }));
  const set = <K extends keyof Persisted>(k: K, v: Persisted[K]) => setF((s) => ({ ...s, [k]: v }));
  useEffect(() => localStorage.setItem(LS, JSON.stringify(f)), [f]);

  const [tcp, setTcp] = useState<any>(null);
  const [tls, setTls] = useState<any>(null);
  const [dns, setDns] = useState<any>(null);
  const [health, setHealth] = useState<Record<string, any>>({});
  const [auto, setAuto] = useState(false);
  const timer = useRef<ReturnType<typeof setInterval> | null>(null);
  const boards = useSavedSources<{ urls: string }>(LS_BOARDS, { urls: '' });
  // a board opened from ⌘K: the health board, with its URLs
  useEffect(() =>
    onOpenItem('health-board', (name) => {
      const b = boards.saved.find((x) => x.name === name);
      if (!b) return;
      setSel('health');
      boards.setPicked(name);
      setF((s) => ({ ...s, urls: b.urls }));
    }),
  );
  const [flashMsg, flash, flashMsgBad] = useFlash();
  /** the panel's outermost element: polling skips its rounds while the panel is not shown */
  const root = useRef<HTMLDivElement>(null);

  // a check the assistant prepared: shown with its fields filled in, its old result cleared; its
  // result goes to the assistant once the user has run it
  const [ai, setAi] = useState<{ tag: AiTag; check: Tool } | null>(null);
  // the fields as they were before the assistant's check, for the user to put back
  const [before, setBefore] = useState<{ f: Persisted; sel: Tool } | null>(null);
  useAiHeld('diag', [ai?.tag], () => setAi(null), () => ai && setSel(ai.check));
  const aiRef = useRef(ai);
  aiRef.current = ai;
  // each check's latest run: a result from a run started before it is dropped
  const seq = useRef({ tcp: 0, tls: 0, dns: 0, health: 0 } as Record<Tool, number>);
  useAiPrepare('diag', (tag, d: { check: Tool; host?: string | null; port?: number | null; urls?: string[] | null }) => {
    // nothing is probed for the assistant until the user presses Check, Auto included
    setAuto(false);
    if (aiRef.current) reportAiResult(aiRef.current.tag, REPLACED);
    else setBefore({ f, sel });
    seq.current[d.check] += 1;
    setSel(d.check);
    setF((s) => ({
      ...s,
      ...(d.check === 'tcp' ? { tcpHost: d.host ?? '', tcpPort: d.port ? String(d.port) : '' } : {}),
      ...(d.check === 'tls' ? { tlsHost: d.host ?? '', tlsPort: String(d.port ?? 443) } : {}),
      ...(d.check === 'dns' ? { dnsHost: d.host ?? '' } : {}),
      ...(d.check === 'health' ? { urls: (d.urls ?? []).join('\n') } : {}),
    }));
    ({ tcp: setTcp, tls: setTls, dns: setDns } as Record<string, (v: any) => void>)[d.check]?.(null);
    if (d.check === 'health') setHealth({});
    setAi({ tag, check: d.check });
  });

  // what each check runs on: a pasted URL or `host:port` read as the host, its port into the port
  // field (a port written out wins; a scheme's only fills an empty field)
  const target = (hostField: string, portField: string) => {
    const t = splitTarget(hostField);
    const port = t.named ? String(t.port) : portField.trim() || (t.port != null ? String(t.port) : '');
    return { host: t.host, port };
  };
  const tcpT = target(f.tcpHost, f.tcpPort);
  const tlsT = target(f.tlsHost, f.tlsPort);
  const dnsHost = splitTarget(f.dnsHost).host;

  // why each check cannot run yet, or null when it can
  const portOk = (p: string) => {
    const n = Number(p);
    return Number.isInteger(n) && n >= 1 && n <= 65535;
  };
  const tcpWhy = !tcpT.host
    ? 'Enter a host first.'
    : !tcpT.port
      ? 'Enter a port first.'
      : !portOk(tcpT.port)
        ? `"${tcpT.port}" is not a port (1–65535).`
        : null;
  const tlsWhy = !tlsT.host
    ? 'Enter a host first.'
    : tlsT.port && !portOk(tlsT.port)
      ? `"${tlsT.port}" is not a port (1–65535).`
      : null;
  const dnsWhy = !dnsHost ? 'Enter a hostname first.' : null;

  /** One run of a check the user pressed: its result shown, and given to the assistant when it
   *  prepared this check, with the target as it was checked (the user may have changed it). */
  const runCheck = async (check: 'tcp' | 'tls' | 'dns', set: (v: any) => void, target: Record<string, unknown>, passed: (r: any) => boolean) => {
    const n = ++seq.current[check];
    const tag = aiRef.current?.check === check ? aiRef.current.tag : null;
    set({ busy: true });
    const r = await post(check, target);
    if (seq.current[check] !== n) return;
    set(r);
    if (tag && aiRef.current?.tag === tag) {
      reportAiResult(tag, { check, target, ...forAssistant(r, passed(r)) });
      setAi(null);
    }
  };
  const runTcp = () => {
    if (tcpWhy || tcp?.busy) return;
    // the fields show what was checked: a pasted URL becomes its host and port
    setF((s) => ({ ...s, tcpHost: tcpT.host, tcpPort: tcpT.port }));
    void runCheck('tcp', setTcp, { host: tcpT.host, port: Number(tcpT.port) }, (r) => r?.open === true);
  };
  const runTls = () => {
    if (tlsWhy || tls?.busy) return;
    setF((s) => ({ ...s, tlsHost: tlsT.host, tlsPort: tlsT.port || '443' }));
    void runCheck('tls', setTls, { host: tlsT.host, port: tlsT.port ? Number(tlsT.port) : 443 }, tlsPassed);
  };
  const runDns = () => {
    if (dnsWhy || dns?.busy) return;
    setF((s) => ({ ...s, dnsHost }));
    void runCheck('dns', setDns, { host: dnsHost }, (r) => r?.ok === true);
  };

  const rows = healthRows(f.urls);
  const urlList = () => rows.urls;
  const envs = useEnvs();
  const env = activeEnv(envs);
  // the secret values a round filled in, masked out of what the board shows
  const [healthSecrets, setHealthSecrets] = useState<string[]>([]);

  // read the latest URLs from a ref so the interval doesn't need f.urls in deps
  // (which would tear down + re-ping on every keystroke).
  const urlsRef = useRef(f.urls);
  urlsRef.current = f.urls;
  const envRef = useRef(env);
  envRef.current = env;
  const [checking, setChecking] = useState(false);
  const healthRunning = useRef(false);
  /** One round over the URLs; `pressed`: the user pressed Check (the assistant gets only such a round). */
  const runHealth = async (pressed = false) => {
    if (healthRunning.current) return;
    healthRunning.current = true;
    const n = ++seq.current.health;
    const tag = pressed && aiRef.current?.check === 'health' ? aiRef.current.tag : null;
    const urls = healthRows(urlsRef.current).urls;
    const got: Record<string, any> = {};
    setChecking(true);
    try {
      const secrets: string[] = [];
      await Promise.all(
        urls.map(async (u) => {
          // {{name}} from the active environment, each line on its own: one unknown name fails its row only
          let url = u;
          let r: any;
          if (u.includes('{{')) {
            try {
              const filled = await resolve({ url: u }, NO_REQUEST_VARS, envRef.current);
              url = filled.rendered.url;
              secrets.push(...filled.secrets);
            } catch (e: any) {
              r = { ok: false, error: `variables: ${e?.message ?? e}` };
            }
          }
          if (!r && !isHttpUrl(url)) r = { ok: false, error: `filled in, it is not an http:// or https:// URL` };
          r ??= await post('ping', { url });
          got[u] = r;
          if (seq.current.health === n) setHealth((h) => ({ ...h, [u]: r }));
        }),
      );
      if (seq.current.health === n) setHealthSecrets(secrets);
    } finally {
      healthRunning.current = false;
      setChecking(false);
    }
    if (tag && seq.current.health === n && aiRef.current?.tag === tag) {
      const urls = Object.fromEntries(Object.entries(got).map(([u, r]) => [u, forAssistant(r, healthOf(r) === 'healthy')]));
      reportAiResult(tag, { check: 'health', passed: Object.values(urls).every((r) => r?.passed), urls });
      setAi(null);
    }
  };

  useEffect(() => {
    if (auto) {
      runHealth();
      // a round is skipped while another panel is in front (or the window is hidden): the board
      // is watched, not the endpoints hammered for no one; it catches up within 10 s of coming back
      timer.current = setInterval(() => {
        if (!document.hidden && root.current?.checkVisibility?.() !== false) void runHealth();
      }, 10000);
    }
    return () => {
      if (timer.current) clearInterval(timer.current);
      timer.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [auto]);

  /** The Check button and what it is waiting for: one row under every check's fields. */
  const checkRow = (busy: boolean, why: string | null, run: () => void, hint: string) => (
    <div className="inline mt-3">
      <button className="btn-primary" disabled={busy || !!why} onClick={run}>
        {busy ? 'Checking…' : 'Check'}
      </button>
      <span className="hint m-0">{why ?? hint}</span>
    </div>
  );

  const title = (id: Tool) => {
    const n = NAV.find((x) => x.id === id)!;
    return (
      <>
        <PanelHead title={n.label} tagline={n.desc} />
        {ai?.check === id && (
          <AiNote
            tag={ai.tag}
            putBack={
              before
                ? {
                    label: 'Put back what was here',
                    onClick: () => {
                      setF(before.f);
                      setSel(before.sel);
                      reportAiResult(ai.tag, PUT_BACK);
                      setAi(null);
                      setBefore(null);
                    },
                  }
                : null
            }
          >
            Check it, then press Check; the assistant reads the result.
          </AiNote>
        )}
      </>
    );
  };

  return (
    <div className={`navlay ${fold ? 'nav-folded' : ''}`} ref={root}>
      <div className="navlist" ref={navlist}>
        <NavTop title="Diag" fold="diag.nav" />
        <div className="navlist-label">Network checks</div>
        {NAV.map((n) => (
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
          </button>
        ))}
      </div>

      <Here.Provider value={HERE[sel]}>
      <div className="navcontent">
        <div className="navcontent-inner">
        {sel === 'tcp' && (
          <>
            {title('tcp')}
            <div className="row">
              <LongField className="grow" aria-label="Host" value={f.tcpHost} spellCheck={false} placeholder="host, e.g. example.com" onChange={(v) => set('tcpHost', v)} onEnter={runTcp} />
              <input className="w-xs" aria-label="Port" value={f.tcpPort} placeholder="443" onChange={(e) => set('tcpPort', e.target.value)} onKeyDown={(e) => e.key === 'Enter' && runTcp()} />
            </div>
            {checkRow(!!tcp?.busy, tcpWhy, runTcp, 'Enter in either field also checks.')}
            {tcp ? (
              <OutcomeView o={outcomeOf(tcp, tcp.open === true, `Passed · port open${tcp.peer ? ` · answered by ${tcp.peer}` : ''}`)} secrets={[]} />
            ) : (
              <Empty
                title="No result yet"
                hint={<>Enter a host and port, e.g. example.com and 443, then press <kbd>Check</kbd>. You get whether a TCP connection opened, and how long it took.</>}
              />
            )}
          </>
        )}

        {sel === 'tls' && (
          <>
            {title('tls')}
            <div className="row">
              <LongField className="grow" aria-label="Host" value={f.tlsHost} spellCheck={false} placeholder="host, e.g. example.com" onChange={(v) => set('tlsHost', v)} onEnter={runTls} />
              <input className="w-xs" aria-label="Port" value={f.tlsPort} placeholder="443" onChange={(e) => set('tlsPort', e.target.value)} onKeyDown={(e) => e.key === 'Enter' && runTls()} />
            </div>
            {checkRow(!!tls?.busy, tlsWhy, runTls, 'Enter in either field also checks.')}
            {tls ? (
              tls.ok ? (
                <div className="mt-3">
                  <OutcomeView
                    o={{
                      ...outcomeOf(tls, true, 'Certificate read'),
                      warn: !tls.authorized || (tls.secondsLeft != null && tls.secondsLeft < 30 * DAY),
                    }}
                    secrets={[]}
                  />
                  {tls.authorized ? (
                    <div className="status ok">Passed · trusted by public clients: the chain verifies against the Mozilla root list{tls.osTrusted === false ? ', though not on this Mac' : ' and on this Mac'}</div>
                  ) : tls.osTrusted ? (
                    <>
                      <div className="status warn">Warning · trusted by this Mac, not by public clients: {tls.authError || 'unknown reason'}</div>
                      <div className="hint mb-3">
                        This Mac trusts the CA that issued it (an internal or corporate CA in its keychain), so programs here connect. A client
                        without that CA (another machine, a container, a CI runner) refuses the connection: install the CA there too, or use a
                        publicly trusted certificate.
                      </div>
                    </>
                  ) : (
                    <>
                      <div className="status bad">Failed · trusted neither by public clients nor by this Mac: {tls.authError || 'unknown reason'}</div>
                      <div className="hint mb-3">
                        The certificate was served, but its chain verifies neither against the Mozilla root list (what public clients trust) nor
                        against this Mac's keychains{tls.osError ? ` (${tls.osError})` : ''}. A self-signed certificate or an internal CA this Mac
                        does not have fails both; a name mismatch means the certificate is for a different hostname than the one requested.
                      </div>
                    </>
                  )}
                  {tls.secondsLeft != null && <ExpiryVerdict expired={!!tls.expired} secondsLeft={tls.secondsLeft} />}
                  <table className="rtable kv-table mt-3">
                    <tbody>
                      <tr>
                        <td>subject</td>
                        <td>
                          {tls.subject ||
                            ((tls.altNames || '').replace(/(DNS|IP):/g, '').split(',')[0]?.trim() ? (
                              <>
                                {(tls.altNames || '').replace(/(DNS|IP):/g, '').split(',')[0].trim()}{' '}
                                <span className="faint">(empty subject; first alt name)</span>
                              </>
                            ) : (
                              '-'
                            ))}
                        </td>
                      </tr>
                      <tr><td>issuer</td><td>{tls.issuer || '-'}</td></tr>
                      <tr><td>valid from</td><td title={tls.validFrom || undefined}>{certDate(tls.validFromIso ?? tls.notBefore, tls.validFrom)}</td></tr>
                      <tr><td>valid to</td><td title={tls.validTo || undefined}>{certDate(tls.validToIso ?? tls.notAfter, tls.validTo, tls.secondsLeft)}</td></tr>
                      <tr><td>days left</td><td>{tls.secondsLeft != null && tls.secondsLeft >= 0 && tls.secondsLeft < DAY ? `0 (${howLong(tls.secondsLeft)})` : (tls.daysLeft ?? '-')}</td></tr>
                      <tr><td>alt names</td><td className="break">{(tls.altNames || '').replace(/(DNS|IP):/g, '') || '-'}</td></tr>
                      <tr>
                        <td>protocol</td>
                        <td>
                          {[tls.protocol, tls.cipher, tls.alpn ? `ALPN ${tls.alpn}` : tls.protocol ? 'no ALPN' : null].filter(Boolean).join(' · ') || '-'}
                        </td>
                      </tr>
                      <tr>
                        <td>chain</td>
                        <td className="break">
                          {Array.isArray(tls.chain) && tls.chain.length
                            ? tls.chain.map((c: { subject: string; issuer: string }, i: number) => (
                                <div key={i}>
                                  {i + 1}. {c.subject || '-'} <span className="faint">issued by {c.issuer || '-'}</span>
                                </div>
                              ))
                            : tls.chainLength != null
                              ? plural(tls.chainLength, 'certificate') + ' served'
                              : '-'}
                        </td>
                      </tr>
                      <tr>
                        <td>timing</td>
                        <td>
                          {tls.tcpMs != null ? `TCP ${tls.tcpMs} ms · ` : ''}
                          {tls.handshakeMs != null ? `TLS handshake ${tls.handshakeMs} ms · ` : ''}total {tls.ms ?? '-'} ms
                        </td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              ) : (
                <OutcomeView o={outcomeOf(tls, false, '')} secrets={[]} />
              )
            ) : (
              <Empty
                title="No result yet"
                hint={<>Enter a host and TLS port, e.g. example.com and 443, then press <kbd>Check</kbd>. You get the issuer, the expiry date and whether the chain is trusted.</>}
              />
            )}
          </>
        )}

        {sel === 'dns' && (
          <>
            {title('dns')}
            <div className="row">
              <LongField className="grow" aria-label="Hostname" value={f.dnsHost} spellCheck={false} placeholder="hostname, e.g. example.com" onChange={(v) => set('dnsHost', v)} onEnter={runDns} />
            </div>
            {checkRow(!!dns?.busy, dnsWhy, runDns, 'Enter in the field also checks.')}
            {dns ? (
              <div className="mt-3">
                <OutcomeView o={outcomeOf(dns, dns.ok === true, 'Passed · name resolved')} secrets={[]} />
                {(dns.resolver || dns.os) && (
                  <table className="rtable kv-table mt-3">
                    <tbody>
                      {(['A', 'AAAA', 'CNAME', 'MX'] as const).map((t) => {
                        const vals: string[] =
                          t === 'MX' ? (dns.MX ?? []).map((m: any) => `${m.exchange} (${m.priority})`) : (dns[t] ?? []);
                        const err = dns.errors?.[t];
                        return (
                          <tr key={t}>
                            <td>{t}</td>
                            <td className="break">
                              {vals.join(', ') || (err ? <span className="faint">{err.code === 'NODATA' ? 'none' : `${err.code}: ${err.message}`}</span> : '-')}
                            </td>
                          </tr>
                        );
                      })}
                      {dns.os && (
                        <tr>
                          <td>this machine</td>
                          <td className="break">
                            {dns.os.ok ? (dns.os.addresses ?? []).join(', ') || '-' : <span className="faint">failed: {dns.os.error}</span>}
                          </td>
                        </tr>
                      )}
                      {dns.resolver && (
                        <tr><td>asked</td><td>{dns.resolver}; "this machine" is what other programs get (hosts file and VPN included)</td></tr>
                      )}
                    </tbody>
                  </table>
                )}
              </div>
            ) : (
              <Empty
                title="No result yet"
                hint={<>Enter a hostname such as example.com, then press <kbd>Check</kbd> to see its A, AAAA, CNAME and MX records.</>}
              />
            )}
          </>
        )}

        {sel === 'health' && (
          <>
            {title('health')}
            <SavedBar
              sources={boards}
              what="board"
              canSave={() => (urlList().length ? null : 'Add a URL first')}
              onSave={(name) => {
                boards.save(name, { urls: f.urls });
                flash(`Saved "${name}"`);
              }}
              onOpen={(b) => set('urls', b.urls)}
              onMessage={flash}
            />
            {flashMsg && <div className={`toast ${flashMsgBad ? 'toast-bad' : ''}`} role={flashMsgBad ? 'alert' : 'status'}>{flashMsg}</div>}
            <label htmlFor="diag-urls">URLs</label>
            <textarea id="diag-urls" rows={4} value={f.urls} spellCheck={false} placeholder={'https://api.example.com/health\nhttps://other.internal/healthz'} onChange={(e) => set('urls', e.target.value)} />
            <div className="hint">
              One http:// or https:// URL per line. <code>{'{{name}}'}</code> takes a value from the active environment
              {env ? <> (<b>{env.name}</b>)</> : ' (none is active: pick one in HTTP, gRPC or WS/SSE → Variables)'}.
            </div>
            {rows.skipped.length > 0 && (
              <div className="hint text-warn" role="status">
                Not checked:{' '}
                {rows.skipped.map((x, i) => (
                  <span key={x.line}>
                    {i > 0 && '; '}line {x.line} (<code>{x.text.length > 60 ? `${x.text.slice(0, 60)}…` : x.text}</code>): {x.why}
                  </span>
                ))}
                .
              </div>
            )}
            <div className="inline mt-3">
              <button className="btn-primary" disabled={checking || urlList().length === 0} onClick={() => runHealth(true)}>
                {checking ? 'Checking…' : 'Check'}
              </button>
              <button
                className={`btn-secondary ${auto ? 'btn-on' : ''}`}
                aria-pressed={auto}
                disabled={!auto && urlList().length === 0}
                title={auto ? 'Stop checking every 10 s' : 'Check again every 10 s while this panel is shown'}
                onClick={() => setAuto(!auto)}
              >
                {auto ? 'Stop polling' : 'Poll every 10 s'}
              </button>
              {auto && <span className="hint m-0">Polling every 10 s</span>}
              {urlList().length === 0 && <span className="hint m-0">Add a URL first.</span>}
              <span className="spacer" />
              {urlList().some((u) => health[u]) && (
                <button
                  className="btn-ghost btn-sm"
                  title="Save the latest result for every URL as a JSON file"
                  onClick={() =>
                    downloadJson(
                      'diag',
                      'health',
                      urlList()
                        .filter((u) => health[u])
                        .map((u) => ({ url: u, health: healthOf(health[u]), ...health[u] })),
                    )
                  }
                >
                  Export JSON
                </button>
              )}
            </div>
            {urlList().length > 0 && Object.keys(health).length > 0 ? (
              <>
              <table className="rtable mt-3">
                <tbody>
                  {urlList().map((u) => {
                    const r = health[u];
                    const h = r ? healthOf(r) : null;
                    return (
                      <tr key={u}>
                        <td className="nowrap">
                          {!h ? (
                            <span className="badge">Not run</span>
                          ) : h === 'healthy' ? (
                            <span className="pill ok">Passed · {r.status}</span>
                          ) : h === 'redirect' ? (
                            <span className="pill warn" title={r.location ? `Location: ${r.location}` : 'no Location header'}>
                              Redirect · {r.status}
                            </span>
                          ) : h === 'error' ? (
                            <span className="pill bad">Failed</span>
                          ) : (
                            <span className="pill bad">Failed · {r.status}</span>
                          )}
                        </td>
                        <td className="nowrap">{r?.ms != null ? `${r.ms} ms` : ''}</td>
                        <td className="break">
                          {u}
                          {h === 'redirect' && <div className="faint">→ {r.location || '(no Location header)'}</div>}
                          {h === 'error' && (
                            <div className="text-bad one-line" title={r.error ? maskSecrets(r.error, healthSecrets) : undefined}>
                              {maskSecrets(r.detail?.message || r.error || 'Unknown error', healthSecrets)}
                            </div>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
              {urlList().map((u) => {
                const r = health[u];
                if (!r || healthOf(r) !== 'error') return null;
                return (
                  <details key={u} className="mt-2">
                    <summary className="break">Why {u} failed</summary>
                    <OutcomeView o={outcomeOf(r, false, '')} secrets={healthSecrets} />
                  </details>
                );
              })}
              {urlList().some((u) => health[u] && healthOf(health[u]) !== 'healthy') && (
                <div className="hint">
                  A 3xx means the endpoint answered with a redirect, not a health result: point the board at the Location it names. A 4xx or 5xx
                  means the service answered, so the problem is in the service rather than the network.
                </div>
              )}
              </>
            ) : (
              <Empty
                title={urlList().length > 0 ? 'No results yet' : 'No URLs yet'}
                hint={
                  urlList().length > 0 ? (
                    <>Press <kbd>Check</kbd> for one pass, or <kbd>Poll every 10 s</kbd> to keep watching. Each row shows a status code and a response time.</>
                  ) : (
                    <>Add one full URL per line above, e.g. https://example.com, then press <kbd>Check</kbd>.</>
                  )
                }
              />
            )}
          </>
        )}
        </div>
      </div>
      </Here.Provider>
    </div>
  );
}
