import { Halves } from '../../components/Fold';
import { useEffect, useMemo, useRef, useState } from 'react';
import { SaveAs } from '../../components/SaveAs';
import { useFlash } from '../../hooks/useFlash';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { SecretField } from '../../components/SecretField';
import { AiReadToggle, Empty, PanelHead, Section } from '../../components/ui';
import { ConfirmChange } from '../../components/ConfirmChange';
import { StaleGuard } from '../../lib/staleGuard';
import { BLANK_TARGET, KubeFields, StateText, looksProd, post, targetProd, type KubeTarget } from '../../components/KubeTarget';
import { AI_RESOLVED, reportAiResult, useAiHeld, useAiPrepare, type AiTag } from '../../ai/assistant';
import { openLog } from '../../lib/nav';
import { MASK } from '../../lib/share';
import { StreamSource } from '../../lib/streams';
import { checkScale } from './scale';
import { plural } from '../../lib/text';

const LS_TARGETS = 'conduit.deploy.targets.v1';
const LS_TARGET_FORM = 'conduit.deploy.target.form.v1';
const LS_CI = 'conduit.deploy.ci.v1';
const LS_CI_FORM = 'conduit.deploy.ci.form.v1';
const LS_MODE = 'conduit.deploy.mode.v1';

type Mode = 'k8s' | 'ci';

function load<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}
function keep(key: string, v: unknown) {
  try {
    localStorage.setItem(key, JSON.stringify(v));
  } catch {
    /* kept in memory only */
  }
}
const flush = async () => (window as unknown as { __conduitFlush?: () => Promise<void> }).__conduitFlush?.();

/** How long ago, short: "40s", "5m", "3h", "2d". */
function ago(iso?: string | null, now = Date.now()): string {
  if (!iso) return '';
  const s = Math.max(0, Math.round((now - Date.parse(iso)) / 1000));
  if (!Number.isFinite(s)) return '';
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}

/** How long something took, short: "45s", "3m 20s", "1h 5m". */
function took(from?: string | null, to?: string | null): string {
  if (!from) return '';
  const ms = (to ? Date.parse(to) : Date.now()) - Date.parse(from);
  if (!Number.isFinite(ms) || ms < 0) return '';
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

/** Re-render every `ms`, so times shown as "ago" stay true. */
function useNow(ms: number) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [ms]);
  return now;
}

/** What the assistant prepares here, by its kind: each side takes its own. The app hands a
 *  target one handler, so the panel holds it and passes each on. */
const prepared = new Map<string, (tag: AiTag, data: any) => void>();
function usePrepared(kind: 'rollout' | 'ci', fn: (tag: AiTag, data: any) => void) {
  const latest = useRef(fn);
  latest.current = fn;
  useEffect(() => {
    const call = (tag: AiTag, data: any) => latest.current(tag, data);
    prepared.set(kind, call);
    return () => {
      if (prepared.get(kind) === call) prepared.delete(kind);
    };
  }, [kind]);
}

export default function DeployPanel() {
  // answered in another window: its confirmation here goes, without answering again
  useEffect(() => {
    const on = (e: Event) => {
      const id = (e as CustomEvent).detail;
      if (kube.get().confirm?.tag?.id === id) kube.set((x) => ({ ...x, confirm: null, confirmError: '' }));
      if (ci.get().confirm?.tag?.id === id) ci.set((x) => ({ ...x, confirm: null, confirmError: '' }));
    };
    window.addEventListener(AI_RESOLVED, on);
    return () => window.removeEventListener(AI_RESOLVED, on);
  }, []);
  useAiPrepare('deploy', (tag, data) => {
    const take = prepared.get(String(data?.kind));
    if (take) take(tag, data);
    else reportAiResult(tag, { sent: false, why: `nothing in the Deploy panel takes a change of kind "${data?.kind}"` });
  });
  const [mode, setMode] = useState<Mode>(() => load<Mode>(LS_MODE, 'k8s'));
  const pick = (m: Mode) => {
    setMode(m);
    keep(LS_MODE, m);
  };
  // the change waiting for the user's confirmation, in the list of what the assistant prepared;
  // Not now there lets it go (the assistant is told by that list)
  const kubeConfirm = kube.use().confirm?.tag;
  const ciConfirm = ci.use().confirm?.tag;
  useAiHeld(
    'deploy',
    [kubeConfirm, ciConfirm],
    (id) => {
      if (kube.get().confirm?.tag?.id === id) kube.set((x) => ({ ...x, confirm: null, confirmError: '' }));
      if (ci.get().confirm?.tag?.id === id) ci.set((x) => ({ ...x, confirm: null, confirmError: '' }));
    },
    (id) => pick(ci.get().confirm?.tag?.id === id ? 'ci' : 'k8s'),
  );
  // a pipeline that succeeded hands over to the rollout it deploys
  const [handOff, setHandOff] = useState<{ target: string; why: string } | null>(null);
  return (
    <Halves>
      <div className="left">
        <PanelHead
          title="Deploy"
          tagline="Follow a Kubernetes rollout (its pods, revisions and events) and restart, scale or roll it back; start and follow a GitHub Actions, GitLab CI or Jenkins pipeline. Every change asks you first."
        />
        <div className="seg seg-sm" role="group" aria-label="What to deploy with">
          <button type="button" className={mode === 'k8s' ? 'on' : ''} aria-pressed={mode === 'k8s'} onClick={() => pick('k8s')}>
            Kubernetes
          </button>
          <button type="button" className={mode === 'ci' ? 'on' : ''} aria-pressed={mode === 'ci'} onClick={() => pick('ci')}>
            Pipelines
          </button>
        </div>
        <div hidden={mode !== 'k8s'}>
          <KubeSide.Left />
        </div>
        <div hidden={mode !== 'ci'}>
          <CiSide.Left />
        </div>
      </div>
      <div className="right">
        <div hidden={mode !== 'k8s'}>
          <KubeSide.Right />
        </div>
        <div hidden={mode !== 'ci'}>
          <CiSide.Right />
        </div>
      </div>
      <KubeSide.Host mode={mode} onShow={() => pick('k8s')} handOff={handOff} clearHandOff={() => setHandOff(null)} />
      <CiSide.Host
        mode={mode}
        onShow={() => pick('ci')}
        onHandOff={(target, why) => {
          setHandOff({ target, why });
          pick('k8s');
        }}
      />
    </Halves>
  );
}

// =====================================================================================
// One store per side, shared by its left and right halves
// =====================================================================================

type Listener = () => void;
/** A small store shared by a side's halves, made on first use: the saved data is in place by
 *  then (it is loaded before the first render, after this module is). */
function createStore<S>(init: () => S) {
  let made: S | undefined;
  const now = () => (made ??= init());
  const listeners = new Set<Listener>();
  return {
    get: now,
    set: (fn: (s: S) => S) => {
      made = fn(now());
      listeners.forEach((l) => l());
    },
    use: (): S => {
      const [, force] = useState(0);
      useEffect(() => {
        const l = () => force((n) => n + 1);
        listeners.add(l);
        return () => void listeners.delete(l);
      }, []);
      return now();
    },
  };
}

// =====================================================================================
// Kubernetes
// =====================================================================================

interface SavedTarget extends KubeTarget {
  name: string;
  aiRead?: boolean;
}

interface Snapshot {
  deployment: {
    name: string;
    revision: number | null;
    replicas: number;
    updated: number;
    ready: number;
    available: number;
    total: number;
    state: string;
    why: string;
    /** the new revision's pods that crash or cannot start */
    failing?: { pod: string; state: string }[];
    /** what `state` does not say: complete, but its pods keep restarting */
    warning?: string | null;
    /** the autoscaler that sizes it: a scale by hand is undone to within these */
    autoscaler?: { name: string; min: number; max: number; desired?: number | null } | null;
    strategy: string;
    images: { container: string; image: string }[];
    conditions: { type: string; status: string; reason?: string; message?: string }[];
  };
  replicaSets: { name: string; revision: number | null; current: boolean; desired: number; ready: number; images: { container: string; image: string }[]; created?: string }[];
  pods: {
    name: string;
    replicaSet: string;
    revision: number | null;
    state: string;
    why: string;
    ready: string;
    restarts: number;
    /** its last run ended badly in the last few minutes, though it may be running now */
    recentCrash?: boolean;
    node?: string;
    started?: string;
    containers: { name: string; ready: boolean; restarts: number; state: string; message: string; lastTerminated?: { reason?: string; exitCode?: number; finishedAt?: string } | null }[];
  }[];
  events: { type?: string; reason?: string; message?: string; object: string; count: number; at?: string }[];
}

type KubeAction = { action: 'restart' } | { action: 'scale'; replicas: number } | { action: 'rollback'; revision: number } | { action: 'pause' } | { action: 'resume' };

/** A change waiting for the user's yes: what, on exactly which Deployment (fixed when it was
 *  asked for, whatever is followed by the time Confirm is pressed), and the assistant's tag when
 *  it asked. */
type KubeConfirm = KubeAction & { target: KubeTarget; tag?: AiTag; note?: string | null };

interface KubeState {
  saved: SavedTarget[];
  picked: string;
  form: KubeTarget;
  following: KubeTarget | null;
  snapshot: Snapshot | null;
  error: string;
  /** what the watches said went wrong, until dismissed or the next Follow */
  notices: string[];
  confirm: KubeConfirm | null;
  busy: boolean;
  confirmError: string;
  /** what was done this session, newest first */
  done: { at: number; what: string; ok: boolean; error?: string }[];
}

const kube = createStore<KubeState>(() => ({
  saved: load<SavedTarget[]>(LS_TARGETS, []),
  picked: '',
  form: { ...BLANK_TARGET, ...load<Partial<KubeTarget>>(LS_TARGET_FORM, {}) },
  following: null,
  snapshot: null,
  error: '',
  notices: [],
  confirm: null,
  busy: false,
  confirmError: '',
  done: [],
}));

let kubeStream: StreamSource | null = null;

const sameTarget = (a: KubeTarget | null, b: KubeTarget | null) =>
  !!a && !!b && a.kubeconfig === b.kubeconfig && a.context === b.context && a.namespace.trim() === b.namespace.trim() && a.deployment.trim() === b.deployment.trim();

/** A notice kept once, newest last, at most five. */
const withNotice = (list: string[], n: string) => [...list.filter((x) => x !== n), n].slice(-5);

/** A pending confirmation dropped because what it was for is no longer shown; the assistant is
 *  told when it asked. */
function dropConfirm(why: string) {
  const c = kube.get().confirm;
  if (!c) return;
  if (c.tag) reportAiResult(c.tag, { sent: false, why });
  kube.set((s) => ({ ...s, confirm: null, confirmError: '' }));
}

function follow(t: KubeTarget, notice?: string) {
  kubeStream?.close();
  if (!sameTarget(kube.get().confirm?.target ?? null, t)) dropConfirm('another Deployment was opened before this change was confirmed');
  kube.set((s) => ({ ...s, following: t, snapshot: null, error: '', notices: notice ? [notice] : [] }));
  const q = new URLSearchParams({ kubeconfig: t.kubeconfig, context: t.context, namespace: t.namespace.trim(), deployment: t.deployment.trim() });
  const es = new StreamSource(`/api/deploy/k8s/watch?${q}`);
  kubeStream = es;
  es.addEventListener('rollout', (e) => kube.set((s) => ({ ...s, snapshot: JSON.parse((e as MessageEvent).data), error: '' })));
  es.addEventListener('notice', (e) => kube.set((s) => ({ ...s, notices: withNotice(s.notices, JSON.parse((e as MessageEvent).data).notice) })));
  es.addEventListener('error', (e) => {
    let error = "the stream from Conduit's server closed";
    try {
      const data = (e as MessageEvent).data;
      if (data) error = JSON.parse(data).error ?? error;
    } catch {
      /* the stream itself failed */
    }
    es.close();
    if (kubeStream === es) kubeStream = null;
    // what was last seen stays up, marked as no longer followed
    kube.set((s) => ({ ...s, error, following: null }));
    dropConfirm(`the Deployment could not be followed any more: ${error}`);
  });
}

function stopFollowing() {
  kubeStream?.close();
  kubeStream = null;
  dropConfirm('the user stopped following the Deployment before confirming');
  kube.set((s) => ({ ...s, following: null }));
}

const describe = (a: KubeAction) =>
  a.action === 'restart'
    ? 'Restart'
    : a.action === 'scale'
      ? `Scale to ${a.replicas}`
      : a.action === 'rollback'
        ? `Roll back to revision ${a.revision}`
        : a.action === 'pause'
          ? 'Pause the rollout'
          : 'Resume the rollout';

/** A saved URL that is not one: said as the field is filled, not after Connect. */
function badUrl(url: string): string | null {
  const u = url.trim();
  if (!u) return null;
  try {
    const parsed = new URL(u);
    return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? null : 'It starts with http:// or https://.';
  } catch {
    return 'Not a URL: it starts with https:// and names the server.';
  }
}

/** Open a web page in the user's browser: the app's own window does not follow a link. */
const openPage = (url: string) => void post('/api/open', { url });

/** An error for the assistant: the provider's or cluster's text, without the values that are
 *  the user's own (the kubeconfig path, a token). The server masks what looks like a secret too. */
const forAssistant = (text: string, own: string[]) => own.filter((x) => x && x.length >= 4).reduce((t, x) => t.split(x).join(MASK), text);

async function runConfirmed() {
  const c = kube.get().confirm;
  if (!c) return;
  const t = c.target;
  kube.set((x) => ({ ...x, busy: true, confirmError: '' }));
  const { tag: _t, note: _n, target: _g, ...action } = c;
  const r = await post('/api/deploy/k8s/action', { ...t, ...action });
  const what = `${describe(c)} ${t.deployment}`;
  kube.set((x) => ({
    ...x,
    busy: false,
    confirm: r.ok ? null : x.confirm,
    confirmError: r.ok ? '' : r.error,
    done: [{ at: Date.now(), what, ok: !!r.ok, error: r.ok ? undefined : r.error }, ...x.done].slice(0, 20),
  }));
  if (c.tag) reportAiResult(c.tag, { sent: true, ok: !!r.ok, error: r.ok ? undefined : forAssistant(String(r.error), [t.kubeconfig]), did: what });
}

function cancelConfirm() {
  const c = kube.get().confirm;
  if (c?.tag) reportAiResult(c.tag, { sent: false, why: 'the user did not confirm it' });
  kube.set((s) => ({ ...s, confirm: null, confirmError: '' }));
}

const KubeSide = {
  Left() {
    const s = kube.use();
    const [flashMsg, flash] = useFlash();
    const confirm = useArmedConfirm();
    const [replacing, setReplacing] = useState('');
    const current = s.saved.find((x) => x.name === s.picked);
    const ready = !!(s.form.context && s.form.namespace.trim() && s.form.deployment.trim());
    const formTarget = { ...s.form, namespace: s.form.namespace.trim(), deployment: s.form.deployment.trim() };
    // the form names another Deployment than the one followed
    const elsewhere = !!s.following && !sameTarget(s.following, formTarget);
    const setForm = (form: KubeTarget) => {
      keep(LS_TARGET_FORM, form);
      kube.set((x) => ({ ...x, form }));
    };
    const persist = (saved: SavedTarget[]) => {
      keep(LS_TARGETS, saved);
      kube.set((x) => ({ ...x, saved }));
    };
    const save = (name: string) => {
      if (name !== s.picked && name !== replacing && s.saved.some((x) => x.name === name)) {
        setReplacing(name);
        return { keepOpen: `"${name}" already exists. Press Save again to replace it.` };
      }
      const old = s.saved.find((x) => x.name === name);
      const strip = (t: KubeTarget) => JSON.stringify([t.kubeconfig, t.context, t.namespace.trim(), t.deployment.trim()]);
      const same = old && strip(old) === strip(s.form);
      persist([...s.saved.filter((x) => x.name !== name), { name, ...s.form, aiRead: same ? old.aiRead : undefined }].sort((a, b) => a.name.localeCompare(b.name)));
      kube.set((x) => ({ ...x, picked: name }));
      setReplacing('');
      return `Saved "${name}"`;
    };
    const start = () => ready && follow(formTarget);
    return (
      <>
        <div className="saved-bar mt-3">
          <select
            value={s.picked}
            aria-label="Saved Deployments"
            onChange={(e) => {
              const t = s.saved.find((x) => x.name === e.target.value);
              kube.set((x) => ({ ...x, picked: e.target.value }));
              setReplacing('');
              if (t) setForm({ kubeconfig: t.kubeconfig, context: t.context, namespace: t.namespace, deployment: t.deployment });
            }}
          >
            <option value="">{s.saved.length ? 'Open a saved Deployment…' : 'No saved Deployments yet'}</option>
            {s.saved.map((t) => (
              <option key={t.name} value={t.name}>
                {t.name}
                {t.aiRead ? ' (AI can read)' : ''}
              </option>
            ))}
          </select>
          <SaveAs suggested={s.picked || s.form.deployment} canSave={() => (ready ? null : 'Pick the context, namespace and Deployment first')} onSave={save} onMessage={flash} />
          <button
            className={`btn-secondary btn-danger ${confirm.showsArmed('delete') ? 'btn-on' : ''}`}
            disabled={!s.picked}
            title="Delete the selected saved Deployment"
            onClick={() => {
              if (!confirm.isArmed('delete')) return confirm.arm('delete');
              confirm.disarm();
              persist(s.saved.filter((x) => x.name !== s.picked));
              kube.set((x) => ({ ...x, picked: '' }));
              void flush();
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
            checked={!!current.aiRead}
            onChange={(on) => persist(s.saved.map((x) => (x.name === current.name ? { ...x, aiRead: on } : x)))}
            hint={
              current.aiRead
                ? `The assistant may read "${current.name}" (its pods, revisions, events and their logs), wait for its rollout, and prepare a restart, scale, rollback, pause or resume for you to confirm.`
                : 'The assistant cannot read this Deployment.'
            }
          />
        )}
        {flashMsg && <div className="toast">{flashMsg}</div>}
        <Section title="Deployment">
          <KubeFields id="dep" value={s.form} onChange={setForm} onEnter={start} live={!!s.following && !elsewhere} />
        </Section>
        <div className="action-bar">
          {s.following && elsewhere && (
            <button className="btn-primary" disabled={!ready} onClick={start}>
              Follow this instead
            </button>
          )}
          {s.following ? (
            <button className="btn-secondary" onClick={stopFollowing}>
              Stop
            </button>
          ) : (
            <button className="btn-primary" disabled={!ready} onClick={start}>
              Follow
            </button>
          )}
          <span className="hint">
            {s.following
              ? elsewhere
                ? `Following ${s.following.deployment} (${s.following.context} / ${s.following.namespace}); the form names another.`
                : `Following ${s.following.deployment} as the cluster changes it.`
              : ready
                ? 'Shows its rollout live: pods, revisions, events.'
                : 'Pick the context, namespace and Deployment.'}
          </span>
        </div>
      </>
    );
  },

  Right() {
    const s = kube.use();
    const now = useNow(5000);
    const [scaleTo, setScaleTo] = useState('');
    const [openPod, setOpenPod] = useState<string | null>(null);
    const snap = s.snapshot;
    const t = s.following;
    // another Deployment: its own pod count and pods, not the last one's
    const followedKey = t ? JSON.stringify([t.kubeconfig, t.context, t.namespace, t.deployment]) : '';
    useEffect(() => {
      setScaleTo('');
      setOpenPod(null);
    }, [followedKey]);
    if (!t && !snap) {
      return (
        <>
          {s.error && (
            <div className="status bad">
              <span role="status">{s.error}</span>
            </div>
          )}
          {s.notices.map((n) => (
            <div key={n} className="status warn">
              <span role="status">{n}</span>
              <button className="btn-ghost btn-sm" aria-label="Dismiss this notice" onClick={() => kube.set((x) => ({ ...x, notices: x.notices.filter((y) => y !== n) }))}>
                ×
              </button>
            </div>
          ))}
          <Empty
            title="No rollout followed"
            hint={
              <>
                Pick a context, namespace and Deployment on the left and press <kbd>Follow</kbd>. Conduit reads your kubeconfig; what it may see and do is what your account may.
              </>
            }
          />
        </>
      );
    }
    const d = snap?.deployment;
    const prod = !!t && targetProd(t);
    const ask = (a: KubeAction) => t && kube.set((x) => ({ ...x, confirm: { ...a, target: t }, confirmError: '' }));
    const logs = (extra: Record<string, unknown>) =>
      t &&
      openLog({
        kind: 'pod',
        kubeconfig: t.kubeconfig,
        context: t.context,
        namespace: t.namespace,
        deployment: t.deployment,
        pod: '',
        container: '',
        previous: false,
        back: '200',
        zone: '0',
        ...extra,
      });
    // its new pods keep failing: it will not finish by waiting
    const stuck = !!d && !!d.failing?.length && d.state !== 'complete';
    const pct = (n: number) => (d && d.replicas ? `${Math.min(100, (n / d.replicas) * 100)}%` : '0%');
    const scale = checkScale(scaleTo, d?.replicas ?? 0);
    return (
      <>
        {s.error && (
          <div className="status bad">
            <span role="status">{s.error}</span>
            {t && (
              <button className="btn-ghost btn-sm" onClick={() => follow(t)}>
                Try again
              </button>
            )}
          </div>
        )}
        {s.notices.map((n) => (
          <div key={n} className="status">
            <span role="status">{n}</span>
            <button className="btn-ghost btn-sm" aria-label="Dismiss this notice" onClick={() => kube.set((x) => ({ ...x, notices: x.notices.filter((y) => y !== n) }))}>
              ×
            </button>
          </div>
        ))}
        {!t && snap && <div className="hint">Stopped: what was last seen. Press Follow to watch it again.</div>}
        {!snap && !s.error && <div className="hint">Reading the rollout…</div>}
        {snap && d && t && (
          <>
            <div className={`rollout-card rollout-${d.state} ${stuck ? 'rollout-stuck' : d.warning ? 'rollout-warning' : ''}`}>
              <div className="rollout-head">
                <b className="mono rollout-name">{d.name}</b>
                <StateText state={d.state} />
                <span className="rollout-why">{d.why}</span>
              </div>
              {d.warning && !stuck && (
                <div className="text-warn" role="status">
                  {d.warning}
                </div>
              )}
              {stuck && (
                <div className="text-bad" role="alert">
                  {(d.failing ?? []).length === d.replicas ? 'All' : `${(d.failing ?? []).length} of the`} new {(d.failing ?? []).length === 1 && d.replicas !== 1 ? 'pods keeps' : 'pods keep'} failing ({[...new Set((d.failing ?? []).map((f) => f.state))].join(', ')}):
                  this rollout will not finish by waiting. Open a pod below for why, or roll back.
                </div>
              )}
              <div className={`rollout-where mono ${prod ? 'text-bad' : 'faint'}`}>
                {prod && <span className="badge badge-bad">production</span>} {t.context} / {t.namespace}
                {d.revision != null && <> · revision {d.revision}</>} · {d.strategy}
              </div>
              <div className="rollout-bar" role="img" aria-label={`${d.updated} of ${d.replicas} updated, ${d.available} available`}>
                <span className="rollout-bar-updated" style={{ width: pct(d.updated) }} />
                <span className="rollout-bar-available" style={{ width: pct(d.available) }} />
              </div>
              <div className="rollout-counts">
                <span>
                  <b>{d.updated}</b>/{d.replicas} updated
                </span>
                <span>
                  <b>{d.ready}</b>/{d.replicas} ready
                </span>
                <span>
                  <b>{d.available}</b>/{d.replicas} available
                </span>
                {d.total > d.replicas && <span className="text-warn">{d.total - d.replicas} extra while rolling</span>}
              </div>
              <div className="rollout-images">
                {d.images.map((i) => (
                  <div key={i.container} className="mono">
                    <span className="faint">{i.container}</span> {i.image}
                  </div>
                ))}
              </div>
              {d.autoscaler && (
                <div className="faint" role="note">
                  Sized by the autoscaler <span className="mono">{d.autoscaler.name}</span>: {d.autoscaler.min} to {d.autoscaler.max} pods
                  {d.autoscaler.desired != null && <>, {d.autoscaler.desired} wanted now</>}.
                </div>
              )}
              <div className="rollout-actions">
                <button className="btn-secondary btn-sm" onClick={() => ask({ action: 'restart' })} title="Replace every pod in turn, as kubectl rollout restart does">
                  Restart
                </button>
                {d.state === 'paused' ? (
                  <button className="btn-secondary btn-sm" onClick={() => ask({ action: 'resume' })} title="Roll out what changed while it was paused, as kubectl rollout resume does">
                    Resume
                  </button>
                ) : (
                  <button className="btn-ghost btn-sm" onClick={() => ask({ action: 'pause' })} title="Hold changes to its pods until resumed, as kubectl rollout pause does">
                    Pause
                  </button>
                )}
                <span className="inline rollout-scale">
                  <label htmlFor="dep-scale" className="m-0">
                    Pods
                  </label>
                  <input
                    id="dep-scale"
                    inputMode="numeric"
                    value={scaleTo}
                    placeholder={String(d.replicas)}
                    aria-invalid={!!scale.error}
                    aria-describedby={scale.error || scale.warn ? 'dep-scale-note' : undefined}
                    onChange={(e) => setScaleTo(e.target.value)}
                  />
                  <button
                    className="btn-secondary btn-sm"
                    disabled={scale.replicas == null || scale.replicas === d.replicas}
                    onClick={() => scale.replicas != null && ask({ action: 'scale', replicas: scale.replicas })}
                  >
                    Scale
                  </button>
                </span>
                <button className="btn-ghost btn-sm" onClick={() => logs({})} title="Every pod's log on one page, each line marked with its pod">
                  Logs of all pods
                </button>
              </div>
              {(scale.error || scale.warn) && (
                <div id="dep-scale-note" className={`hint ${scale.error ? 'text-bad' : 'text-warn'}`} role="note">
                  {scale.error ?? scale.warn}
                </div>
              )}
              {s.done.length > 0 && (
                <ul className="rollout-done" aria-label="Changes made here">
                  {s.done.slice(0, 3).map((x) => (
                    <li key={x.at} className={x.ok ? '' : 'text-bad'}>
                      {new Date(x.at).toLocaleTimeString()} · {x.what} {x.ok ? '— sent to the cluster' : `— failed: ${x.error}`}
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <Section title={`Pods (${snap.pods.length})`}>
              {snap.pods.length === 0 ? (
                <div className="hint">No pods{d.replicas === 0 ? ': it is scaled to zero.' : ' yet.'}</div>
              ) : (
                <div className="table-scroll">
                  <table className="rtable data-table stack-table">
                    <thead>
                      <tr>
                        <th>Pod</th>
                        <th>Rev</th>
                        <th>State</th>
                        <th>Ready</th>
                        <th>Restarts</th>
                        <th>Age</th>
                        <th>Node</th>
                      </tr>
                    </thead>
                    <tbody>
                      {snap.pods.map((p) => {
                        const bad = /BackOff|Err|Error|OOMKilled|Failed|CreateContainer|Invalid/i.test(p.state);
                        const warn = !bad && (p.state !== 'Running' || !!p.recentCrash);
                        const open = openPod === p.name;
                        return (
                          <PodRows
                            key={p.name}
                            p={p}
                            bad={bad}
                            warn={warn}
                            open={open}
                            now={now}
                            onToggle={() => setOpenPod(open ? null : p.name)}
                            onLogs={(previous, container) => logs({ pod: p.name, container: container ?? '', previous })}
                          />
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )}
            </Section>

            <Section title="Revisions">
              <div className="table-scroll">
                <table className="rtable data-table stack-table">
                  <thead>
                    <tr>
                      <th>Rev</th>
                      <th>Image</th>
                      <th>Pods</th>
                      <th>Age</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {snap.replicaSets.map((r) => (
                      <tr key={r.name} className={`stack-row ${r.current ? 'row-current' : ''}`}>
                        <td className="mono">
                          {r.revision ?? '?'}
                          {r.current && <span className="badge">running</span>}
                        </td>
                        <td className="mono cell-wrap" data-label="image">
                          {r.images.map((i) => i.image).join(', ')}
                        </td>
                        <td className="mono" data-label="pods">
                          {r.ready}/{r.desired}
                        </td>
                        <td className="mono" data-label="age">
                          {ago(r.created, now)}
                        </td>
                        <td className="cell-actions">
                          {!r.current && r.revision != null && (
                            <button className="btn-ghost btn-sm" onClick={() => ask({ action: 'rollback', revision: r.revision! })}>
                              Roll back to this
                            </button>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </Section>

            <Section title="Events">
              {snap.events.length === 0 ? (
                <div className="hint">No recent events (the cluster keeps them for about an hour).</div>
              ) : (
                <ul className="events-list">
                  {snap.events.map((e, i) => (
                    <li key={i} className={e.type === 'Warning' ? 'event-warning' : ''}>
                      <span className="mono faint event-age">{ago(e.at, now)}</span>
                      <span className={`event-reason ${e.type === 'Warning' ? 'text-bad' : ''}`}>{e.reason}</span>
                      <span className="mono faint event-object">{e.object}</span>
                      <span className="event-message">
                        {e.message}
                        {e.count > 1 && <span className="faint"> ×{e.count}</span>}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </Section>
          </>
        )}
      </>
    );
  },

  /** The confirmation, and what the assistant prepares: kept outside both halves so either can
   *  be hidden. */
  Host({ mode, onShow, handOff, clearHandOff }: { mode: Mode; onShow: () => void; handOff: { target: string; why: string } | null; clearHandOff: () => void }) {
    const s = kube.use();
    // a pipeline that deployed: the rollout it started, followed
    useEffect(() => {
      if (!handOff) return;
      const t = kube.get().saved.find((x) => x.name === handOff.target);
      if (t) {
        kube.set((x) => ({ ...x, picked: t.name, form: { kubeconfig: t.kubeconfig, context: t.context, namespace: t.namespace, deployment: t.deployment } }));
        follow(t, handOff.why);
      } else {
        // renamed or deleted since the source was saved: said, not dropped
        kube.set((x) => ({ ...x, notices: withNotice(x.notices, `${handOff.why.replace(/: following the rollout of .*$/, '')}, but the saved Deployment "${handOff.target}" no longer exists: pick the one to follow, and save the source again with it.`) }));
      }
      clearHandOff();
    }, [handOff, clearHandOff]);
    usePrepared('rollout', (tag, data) => {
      const t = kube.get().saved.find((x) => x.name === data.name);
      if (!t) return reportAiResult(tag, { sent: false, why: `there is no saved Deployment named "${data.name}"` });
      onShow();
      const target: KubeTarget = { kubeconfig: t.kubeconfig, context: t.context, namespace: t.namespace, deployment: t.deployment };
      if (!sameTarget(kube.get().following, target)) follow(target);
      kube.set((x) => ({ ...x, picked: t.name, form: target }));
      const action: KubeAction =
        data.action === 'scale'
          ? { action: 'scale', replicas: data.replicas }
          : data.action === 'rollback'
            ? { action: 'rollback', revision: data.revision }
            : data.action === 'pause' || data.action === 'resume'
              ? { action: data.action }
              : { action: 'restart' };
      // one waiting at a time: an earlier one the user had not answered is declined
      const before = kube.get().confirm;
      if (before?.tag) reportAiResult(before.tag, { sent: false, why: 'the assistant prepared another change before this one was answered' });
      kube.set((x) => ({ ...x, confirm: { ...action, target, tag, note: tag.note }, confirmError: '' }));
    });
    const c = s.confirm;
    if (!c || mode !== 'k8s') return null;
    const t = c.target;
    const prod = targetProd(t);
    // what the rollout is now, when it is the one shown; until it is read, nothing to confirm on
    const shown = sameTarget(s.following, t) ? s.snapshot : null;
    const d = shown?.deployment;
    const rs = c.action === 'rollback' ? shown?.replicaSets.find((r) => r.revision === c.revision) : undefined;
    return (
      <ConfirmChange
        title={`${describe(c)} on ${t.deployment}?`}
        where={`${t.context} / ${t.namespace} / ${t.deployment}`}
        prod={prod}
        note={c.note}
        confirm={describe(c)}
        busy={s.busy}
        ready={!!d}
        error={s.confirmError}
        onConfirm={() => void runConfirmed()}
        onCancel={cancelConfirm}
      >
        {!d && <p className="confirm-what">Reading the rollout…</p>}
        {/* one paragraph for what the change does, whichever it is: an empty one for each other
            action left gaps */}
        {d && (
          <p className="confirm-what">
            {c.action === 'restart' && (
              <>
                Every pod is replaced in turn, the way <code>kubectl rollout restart</code> does it: new pods start before old ones stop, as the Deployment's strategy allows.
              </>
            )}
            {c.action === 'scale' && (
              <>
                From {plural(d.replicas, 'pod')} to <b>{c.replicas}</b>.{c.replicas === 0 && ' With none, it serves nothing until scaled up again.'}
              </>
            )}
            {c.action === 'pause' && (
              <>
                Changes to its pods wait until it is resumed, as <code>kubectl rollout pause</code> does; the pods running now keep running.
              </>
            )}
            {c.action === 'resume' && (
              <>
                What changed while it was paused rolls out now, as <code>kubectl rollout resume</code> does.
              </>
            )}
            {c.action === 'rollback' && (
              <>
                Back to revision <b>{c.revision}</b>
                {rs ? (
                  <>
                    : <span className="mono">{rs.images.map((i) => i.image).join(', ')}</span>
                  </>
                ) : (
                  ' (no longer listed: the cluster may have dropped it)'
                )}
                . It rolls out like any change, as <code>kubectl rollout undo</code> does.
              </>
            )}
          </p>
        )}
        {c.action === 'scale' && d && checkScale(String(c.replicas), d.replicas).warn && (
          <p className="confirm-what text-warn" role="note">
            {checkScale(String(c.replicas), d.replicas).warn}
          </p>
        )}
        {c.action === 'scale' && d?.autoscaler && (
          <p className="confirm-what text-warn" role="note">
            The autoscaler <span className="mono">{d.autoscaler.name}</span> keeps it between {d.autoscaler.min} and {d.autoscaler.max} pods: it will change this
            back {c.replicas < d.autoscaler.min || c.replicas > d.autoscaler.max ? 'at once' : 'as load changes'}. Change the autoscaler to keep a size.
          </p>
        )}
      </ConfirmChange>
    );
  },
};

function PodRows({
  p,
  bad,
  warn,
  open,
  now,
  onToggle,
  onLogs,
}: {
  p: Snapshot['pods'][number];
  bad: boolean;
  warn: boolean;
  open: boolean;
  now: number;
  onToggle: () => void;
  onLogs: (previous: boolean, container?: string) => void;
}) {
  return (
    <>
      <tr className={`pod-row stack-row ${open ? 'open' : ''}`}>
        <td>
          <button type="button" className="pod-toggle mono" aria-expanded={open} onClick={onToggle}>
            {p.name}
          </button>
        </td>
        <td className="mono" data-label="rev">
          {p.revision ?? ''}
        </td>
        <td className={bad ? 'text-bad' : warn ? 'text-warn' : 'text-ok'} title={p.why || undefined} data-label="state">
          {p.state}
          {p.recentCrash && !bad && <span className="faint"> · crashed lately</span>}
        </td>
        <td className="mono" data-label="ready">
          {p.ready}
        </td>
        <td className={`mono ${p.restarts > 0 ? 'text-warn' : ''}`} data-label="restarts">
          {p.restarts}
        </td>
        <td className="mono" data-label="age">
          {ago(p.started, now)}
        </td>
        <td className="mono faint cell-wrap" data-label="node">
          {p.node ?? ''}
        </td>
      </tr>
      {open && (
        <tr className="pod-detail stack-detail">
          <td colSpan={7}>
            {/* the pod's reason, unless a container below says the same */}
            {p.why && !p.containers.some((c) => c.message === p.why) && <div className="pod-why">{p.why}</div>}
            {p.containers.map((c) => (
              <div key={c.name} className="pod-container">
                <div className="inline">
                  <b className="mono">{c.name}</b>
                  <span className={c.ready ? 'text-ok' : 'text-warn'}>{c.state}</span>
                  {c.restarts > 0 && <span className="faint">{c.restarts} restarts</span>}
                  <span className="grow" />
                  <button className="btn-ghost btn-sm" onClick={() => onLogs(false, c.name)}>
                    Logs
                  </button>
                  {c.restarts > 0 && (
                    <button className="btn-ghost btn-sm" onClick={() => onLogs(true, c.name)} title="The log of its run before the last restart: why it stopped">
                      Logs before the last restart
                    </button>
                  )}
                </div>
                {c.message && <div className="pod-message mono">{c.message}</div>}
                {c.lastTerminated?.reason && (
                  <div className="faint">
                    Last run ended: <span className={c.lastTerminated.reason === 'Completed' ? '' : 'text-bad'}>{c.lastTerminated.reason}</span>
                    {c.lastTerminated.exitCode != null && <> (exit code {c.lastTerminated.exitCode})</>}
                    {c.lastTerminated.finishedAt && <>, {ago(c.lastTerminated.finishedAt, now)} ago</>}
                  </div>
                )}
              </div>
            ))}
          </td>
        </tr>
      )}
    </>
  );
}

// =====================================================================================
// Pipelines
// =====================================================================================

type Provider = 'github' | 'gitlab' | 'jenkins';

interface CiSource {
  provider: Provider;
  url: string;
  token: string;
  user: string;
  project: string;
  /** a saved Deployment to follow once a run of this source succeeds */
  then: string;
}

interface SavedCi extends CiSource {
  name: string;
  aiRead?: boolean;
  /** looked at every quarter of an hour; a red pipeline opens a task */
  watch?: boolean;
}

interface Pipeline {
  id: string;
  name: string;
  path?: string;
}

interface Run {
  id: string;
  number?: number | string;
  title?: string;
  status: string;
  branch?: string;
  sha?: string;
  actor?: string;
  event?: string;
  created?: string;
  /** when it left the queue, where the provider says */
  started?: string;
  updated?: string;
  url?: string;
}

interface Job {
  id: string;
  name: string;
  stage?: string;
  status: string;
  started?: string;
  finished?: string;
  steps?: { name: string; status: string; started?: string; finished?: string }[];
}

interface Input {
  name: string;
  kind: string;
  required?: boolean;
  default?: unknown;
  options?: string[];
  description?: string;
}

type CiAction = { action: 'trigger'; ref: string; inputs: Record<string, string> } | { action: 'cancel'; run: string } | { action: 'rerun'; run: string; failedOnly: boolean };

const CI_BLANK: CiSource = { provider: 'github', url: '', token: '', user: '', project: '', then: '' };
const PROVIDERS: [Provider, string][] = [
  ['github', 'GitHub Actions'],
  ['gitlab', 'GitLab CI'],
  ['jenkins', 'Jenkins'],
];
const FINISHED = new Set(['success', 'failed', 'cancelled', 'skipped']);

type Src = { provider: Provider; url: string; token: string; user: string; project: string };

/** A change waiting for the user's yes, on exactly the source, pipeline and run it was asked for
 *  (whatever is shown by the time Confirm is pressed); the input kinds say which values to hide. */
type CiConfirm = CiAction & {
  source: Src;
  sourceLabel: string;
  pipeline: string;
  pipelineName: string;
  kinds: Record<string, string>;
  /** whether `kinds` is what the pipeline declares: read in the form, or by the check of a
   *  trigger the assistant prepared. Until it is, every input value is hidden, as any of them
   *  could be a password */
  kindsKnown: boolean;
  /** a prepared trigger's inputs are being checked: nothing to confirm until they are */
  checking?: boolean;
  /** the user asked to see the values whose kinds could not be read */
  reveal?: boolean;
  tag?: AiTag;
  note?: string | null;
  /** cancel, rerun: the run it acts on as the provider lists it; null while it is read */
  about?: Run | null;
  /** why there is nothing to confirm yet (the run is not this pipeline's, an input is missing) */
  problem?: string;
  /** what may be wrong but can still be confirmed (an input the pipeline does not declare) */
  caution?: string;
};

/** Whether a saved source is looked at by itself, and how it stood at the last look. */
function EyeToggle({ name, checked, onChange }: { name: string; checked: boolean; onChange: (on: boolean) => Promise<void> }) {
  const [said, setSaid] = useState('');
  const look = async () => {
    setSaid('Looking…');
    const r = await post('/api/deploy/ci/look', {});
    const seen = (r.sources as { source: string; problem: string | null; heads: { name: string; red: boolean }[] }[] | undefined)?.find((x) => x.source === name);
    const red = seen?.heads.filter((h) => h.red).map((h) => h.name) ?? [];
    setSaid(!r.ok ? r.error : !seen ? '' : seen.problem ? `Could not be read: ${seen.problem}` : red.length ? `Red now: ${red.join(', ')}. The reason is in a task (AI, Tasks).` : seen.heads.length ? 'All green now.' : 'No finished run on the default branch yet.');
  };
  return (
    <div className="ai-read">
      <label className="check">
        <input type="checkbox" checked={checked} onChange={(e) => void onChange(e.target.checked).then(look)} />
        Keep an eye on it
      </label>
      <div className="hint" role="status">
        {said || 'Looks every 15 minutes while Conduit is open. When the default branch turns red, it opens a task with the job and step that failed (and the end of its log, if AI can read is ticked) and tells you once.'}
      </div>
    </div>
  );
}

interface CiState {
  saved: SavedCi[];
  picked: string;
  form: CiSource;
  connected: (CiSource & { name?: string }) | null;
  pipelines: Pipeline[];
  pipeline: string;
  runs: Run[];
  run: string | null;
  detail: { run: Run; jobs: Job[] } | null;
  job: string | null;
  log: { text: string; next: number; more: boolean; pending?: string };
  error: string;
  /** what a change said besides done (started, but its run not found yet) */
  notice: string;
  /** the trigger form: open while the user fills it; `extra` are GitLab's free variables */
  trigger: { ref: string; refs: string[]; inputs: Input[]; values: Record<string, string>; extra: { id: number; k: string; v: string }[]; error?: string; loading: boolean } | null;
  confirm: CiConfirm | null;
  busy: boolean;
  confirmError: string;
  /** the pipelines being listed after Connect */
  connecting: boolean;
  /** a run started, re-run or opened here, followed until it ends (then the Deployment of `then`); armed
   *  once it is seen not finished, so a re-run's old status does not count as its end */
  watching: { id: string; armed: boolean } | null;
}

const ci = createStore<CiState>(() => ({
  saved: load<SavedCi[]>(LS_CI, []),
  picked: '',
  form: { ...CI_BLANK, ...load<Partial<CiSource>>(LS_CI_FORM, {}), token: '' },
  connected: null,
  pipelines: [],
  pipeline: '',
  runs: [],
  run: null,
  detail: null,
  job: null,
  log: { text: '', next: 0, more: false },
  error: '',
  notice: '',
  trigger: null,
  confirm: null,
  busy: false,
  confirmError: '',
  connecting: false,
  watching: null,
}));

const srcOf = (c: CiSource): Src => ({ provider: c.provider, url: c.url.trim(), token: c.token, user: c.user.trim(), project: c.project.trim() });
const src = () => {
  const c = ci.get().connected;
  return c ? srcOf(c) : null;
};

/** Each connect starts a new generation: an answer for an older one is dropped rather than shown
 *  over the new. */
let connGen = 0;
/** The same for the open job's log (`log`) and what the picked pipeline takes (`inputs`): dropped
 *  when another job or pipeline is opened. */
const ciGuard = new StaleGuard();
/** whether a log read still out is for the job shown */
let logReading = () => false;

async function loadRuns() {
  const s = ci.get();
  const source = src();
  const gen = connGen;
  if (!source || !s.pipeline) return;
  const r = await post('/api/deploy/ci/runs', { source, pipeline: s.pipeline });
  if (gen !== connGen || ci.get().pipeline !== s.pipeline) return;
  ci.set((x) => ({ ...x, runs: r.ok ? r.runs : x.runs, error: r.ok ? '' : r.error }));
}

async function loadRun() {
  const s = ci.get();
  const source = src();
  const gen = connGen;
  if (!source || !s.run) return;
  const r = await post('/api/deploy/ci/run', { source, pipeline: s.pipeline, run: s.run });
  if (gen !== connGen || ci.get().run !== s.run) return;
  if (!r.ok) return ci.set((x) => ({ ...x, error: r.error }));
  ci.set((x) => {
    const w = x.watching;
    const id = String(r.run?.id);
    // a run opened while it runs is followed too: told when it ends, and on success the rollout
    const armed = !FINISHED.has(r.run?.status) ? (w && w.id === id ? { ...w, armed: true } : { id, armed: true }) : w;
    return {
      ...x,
      detail: { run: r.run, jobs: r.jobs },
      // the list says what the open run says, between its own refreshes
      runs: x.runs.map((run) => (String(run.id) === String(r.run?.id) ? { ...run, ...r.run } : run)),
      error: '',
      watching: armed,
      job: x.job ?? (r.jobs.find((j: Job) => j.status === 'failed') ?? r.jobs.find((j: Job) => j.status === 'running'))?.id ?? null,
    };
  });
}

/** Open a run's job (or none): its log starts over. */
function openJob(job: string | null) {
  ciGuard.drop('log');
  ci.set((x) => ({ ...x, job, log: { text: '', next: 0, more: false } }));
}

/** Open a run: its jobs are read again, and the job to show is chosen from them. */
function openRun(run: string | null) {
  ciGuard.drop('log');
  ci.set((x) => ({ ...x, run, detail: null, job: null, log: { text: '', next: 0, more: false } }));
}

/** Show another pipeline: its runs are read afresh, and the last one's log or inputs still being
 *  read are dropped when they come. */
function pickPipeline(pipeline: string) {
  ciGuard.drop('log');
  ciGuard.drop('inputs');
  ci.set((x) => ({ ...x, pipeline, runs: [], run: null, detail: null, job: null, trigger: null, log: { text: '', next: 0, more: false } }));
}

async function loadLog(fromStart = false) {
  const s = ci.get();
  const source = src();
  if (!source || !s.run || !s.job || logReading()) return;
  // one read of a job at a time: a slow one answered twice from the same offset would add its text
  // twice. Another job's does not hold this one up
  const current = ciGuard.begin('log');
  logReading = current;
  const from = fromStart ? 0 : s.log.next;
  const r = await post('/api/deploy/ci/log', { source, pipeline: s.pipeline, run: s.run, job: s.job, from });
  if (!current()) return;
  ciGuard.drop('log');
  if (!r.ok) return ci.set((x) => ({ ...x, log: { ...x.log, more: false, pending: r.error } }));
  ci.set((x) => ({ ...x, log: { text: (fromStart ? '' : x.log.text) + (r.text ?? ''), next: r.next ?? 0, more: !!r.more, pending: r.pending } }));
}

const ciDescribe = (a: CiAction, about?: Run | null) => {
  const run = about ? `#${about.number ?? about.id}` : a.action === 'trigger' ? '' : a.run;
  return a.action === 'trigger' ? (a.ref ? `Run on ${a.ref}` : 'Run it') : a.action === 'cancel' ? `Cancel run ${run}` : a.failedOnly ? `Re-run the failed jobs of ${run}` : `Re-run ${run}`;
};

/** The run a cancel or re-run acts on, as listed or as the provider gives it, put on the
 *  confirmation still waiting for it; or why it is not this pipeline's. */
async function lookUpRun(source: Src, pipeline: string, run: string) {
  const s = ci.get();
  const listed = s.runs.find((r) => String(r.id) === run) ?? (s.detail && String(s.detail.run.id) === run ? s.detail.run : undefined);
  const r = listed ? { ok: true, run: listed } : await post('/api/deploy/ci/run', { source, pipeline, run });
  ci.set((x) => {
    const c = x.confirm;
    if (!c || c.action === 'trigger' || c.run !== run || c.pipeline !== pipeline) return x;
    return r.ok ? { ...x, confirm: { ...c, about: r.run } } : { ...x, confirm: { ...c, about: undefined, problem: `Run ${run} could not be read in ${c.pipelineName}: ${r.error}` } };
  });
}

/** A trigger the assistant prepared, checked against what the pipeline takes: its password
 *  inputs hidden, a required one left out said, an input it does not declare pointed out. */
async function checkInputs(source: Src, pipeline: string) {
  const r = await post('/api/deploy/ci/inputs', { source, pipeline });
  ci.set((x) => {
    const c = x.confirm;
    if (!c || c.action !== 'trigger' || c.pipeline !== pipeline) return x;
    if (!r.ok) return { ...x, confirm: { ...c, checking: false, caution: `What it takes could not be read (${r.error}), so its values stay hidden: check them before you run it.` } };
    const inputs: Input[] = r.inputs ?? [];
    const kinds = Object.fromEntries(inputs.map((i) => [i.name, i.kind]));
    const missing = inputs.filter((i) => i.required && i.default == null && !(c.inputs[i.name] ?? '').trim()).map((i) => i.name);
    // GitLab takes any variable; the others only what the pipeline declares
    const unknown = c.source.provider === 'gitlab' ? [] : Object.keys(c.inputs).filter((k) => !kinds[k]);
    const options = inputs.filter((i) => i.kind === 'choice' && i.options?.length && c.inputs[i.name] != null && !i.options.includes(c.inputs[i.name])).map((i) => `${i.name} (one of ${i.options!.join(', ')})`);
    return {
      ...x,
      confirm: {
        ...c,
        kinds,
        kindsKnown: true,
        checking: false,
        problem: missing.length ? `It needs ${missing.join(', ')}: the assistant left ${missing.length > 1 ? 'them' : 'it'} out.` : options.length ? `Not a choice it offers: ${options.join('; ')}.` : undefined,
        caution: unknown.length ? `${unknown.join(', ')} ${unknown.length > 1 ? 'are' : 'is'} not among its inputs.` : undefined,
      },
    };
  });
}

/** Ask for a change on what is shown now: the source, pipeline and input kinds go with it. */
function askCi(a: CiAction, extra: { tag?: AiTag; note?: string | null } = {}) {
  const s = ci.get();
  const c = s.connected;
  if (!c) return;
  const kinds = Object.fromEntries((s.trigger?.inputs ?? []).map((i) => [i.name, i.kind]));
  const sourceLabel = `${PROVIDERS.find(([id]) => id === c.provider)?.[1]} · ${c.project || c.url}`;
  const pipelineName = s.pipelines.find((p) => p.id === s.pipeline)?.name ?? s.pipeline;
  const source = srcOf(c);
  // one filled in the form was checked there; one the assistant prepared is checked here
  const check = a.action === 'trigger' && !!extra.tag;
  ci.set((x) => ({ ...x, confirm: { ...a, source, sourceLabel, pipeline: s.pipeline, pipelineName, kinds, kindsKnown: !check, checking: check, about: a.action === 'trigger' ? undefined : null, ...extra }, confirmError: '' }));
  if (a.action !== 'trigger') void lookUpRun(source, s.pipeline, a.run);
  else if (check) void checkInputs(source, s.pipeline);
}

async function ciRunConfirmed() {
  const c = ci.get().confirm;
  if (!c) return;
  ci.set((x) => ({ ...x, busy: true, confirmError: '' }));
  const { source, pipeline } = c;
  const path = c.action === 'trigger' ? 'trigger' : c.action;
  const body =
    c.action === 'trigger' ? { source, pipeline, ref: c.ref, inputs: c.inputs } : c.action === 'cancel' ? { source, pipeline, run: c.run } : { source, pipeline, run: c.run, failedOnly: c.failedOnly };
  const r = await post(`/api/deploy/ci/${path}`, body);
  // a Jenkins re-run is a new build, with its own number; elsewhere the run keeps its id
  const started: string | null = c.action === 'trigger' || (c.action === 'rerun' && source.provider === 'jenkins') ? (r.run ?? null) : c.action === 'rerun' ? c.run : null;
  // the run it started is shown only when its source and pipeline still are
  const here = sameSrc(src(), source) && ci.get().pipeline === pipeline;
  if (started && here) openRun(String(started));
  ci.set((x) => ({
    ...x,
    busy: false,
    confirm: r.ok ? null : x.confirm,
    confirmError: r.ok ? '' : r.error,
    trigger: r.ok && c.action === 'trigger' ? null : x.trigger,
    watching: started && here ? { id: String(started), armed: false } : x.watching,
    notice: r.ok && r.note ? r.note : '',
  }));
  if (c.tag) reportAiResult(c.tag, { sent: true, ok: !!r.ok, error: r.ok ? undefined : forAssistant(String(r.error), [source.token, source.url]), note: r.note, did: ciDescribe(c, c.about), run: started });
  if (here) {
    void loadRuns();
    if (started) void loadRun();
  }
}

const sameSrc = (a: Src | null, b: Src | null) => !!a && !!b && a.provider === b.provider && a.url === b.url && a.project === b.project && a.user === b.user;

function ciCancelConfirm() {
  const c = ci.get().confirm;
  if (c?.tag) reportAiResult(c.tag, { sent: false, why: 'the user did not confirm it' });
  ci.set((s) => ({ ...s, confirm: null, confirmError: '' }));
}

/** Connect to a source: its pipelines, and the latest runs of the first. A confirmation waiting
 *  for another source is dropped. Says whether it worked, and why not. */
async function connect(source: CiSource & { name?: string }): Promise<string | null> {
  const gen = ++connGen;
  ciGuard.drop('log');
  ciGuard.drop('inputs');
  const pending = ci.get().confirm;
  if (pending && !sameSrc(pending.source, srcOf(source))) {
    if (pending.tag) reportAiResult(pending.tag, { sent: false, why: 'another pipeline source was opened before this change was confirmed' });
    ci.set((x) => ({ ...x, confirm: null, confirmError: '' }));
  }
  ci.set((x) => ({ ...x, connected: source, connecting: true, pipelines: [], pipeline: '', runs: [], run: null, detail: null, job: null, error: '', watching: null, trigger: null }));
  const r = await post('/api/deploy/ci/pipelines', { source: srcOf(source) });
  if (gen !== connGen) return 'another source was opened meanwhile';
  if (!r.ok) {
    ci.set((x) => ({ ...x, error: r.error, connected: null, connecting: false }));
    return r.error;
  }
  const first: string = r.pipelines[0]?.id ?? '';
  ci.set((x) => ({ ...x, pipelines: r.pipelines, pipeline: x.pipeline || first, connecting: false }));
  void loadRuns();
  return null;
}

const CiSide = {
  Left() {
    const s = ci.use();
    const targets = kube.use().saved;
    const [flashMsg, flash] = useFlash();
    const confirm = useArmedConfirm();
    const [replacing, setReplacing] = useState('');
    const f = s.form;
    const current = s.saved.find((x) => x.name === s.picked);
    const urlProblem = badUrl(f.url);
    // GitHub and GitLab fall back to github.com and gitlab.com; Jenkins has no such default
    const ready = !!(f.token || f.provider === 'jenkins') && (f.provider === 'jenkins' ? !!f.url.trim() : !!f.project.trim()) && !urlProblem;
    const set = <K extends keyof CiSource>(k: K, v: CiSource[K]) => {
      const form = { ...ci.get().form, [k]: v };
      // the token is kept with a saved source (in the Keychain), never in the form left behind
      keep(LS_CI_FORM, { ...form, token: '' });
      ci.set((x) => ({ ...x, form }));
    };
    const persist = (saved: SavedCi[]) => {
      keep(LS_CI, saved);
      ci.set((x) => ({ ...x, saved }));
    };
    const save = (name: string) => {
      if (name !== s.picked && name !== replacing && s.saved.some((x) => x.name === name)) {
        setReplacing(name);
        return { keepOpen: `"${name}" already exists. Press Save again to replace it.` };
      }
      const old = s.saved.find((x) => x.name === name);
      const strip = (c: CiSource) => JSON.stringify([c.provider, c.url.trim(), c.token, c.user.trim(), c.project.trim(), c.then]);
      const same = old && strip(old) === strip(f);
      persist([...s.saved.filter((x) => x.name !== name), { name, ...f, aiRead: same ? old.aiRead : undefined, watch: same ? old.watch : undefined }].sort((a, b) => a.name.localeCompare(b.name)));
      ci.set((x) => ({ ...x, picked: name }));
      setReplacing('');
      return `Saved "${name}"`;
    };
    const urlHint: Record<Provider, string> = {
      github: 'https://api.github.com (empty), or GitHub Enterprise: https://github.example.com/api/v3',
      gitlab: 'https://gitlab.com (empty), or your GitLab',
      jenkins: 'https://jenkins.example.com',
    };
    return (
      <>
        <div className="saved-bar mt-3">
          <select
            value={s.picked}
            aria-label="Saved pipeline sources"
            onChange={(e) => {
              const c = s.saved.find((x) => x.name === e.target.value);
              setReplacing('');
              ci.set((x) => ({ ...x, picked: e.target.value, form: c ? { ...CI_BLANK, ...c } : x.form }));
            }}
          >
            <option value="">{s.saved.length ? 'Open a saved source…' : 'No saved sources yet'}</option>
            {s.saved.map((c) => (
              <option key={c.name} value={c.name}>
                {c.name}
                {c.aiRead ? ' (AI can read)' : ''}
              </option>
            ))}
          </select>
          <SaveAs suggested={s.picked || f.project.split('/').pop()} canSave={() => (ready ? null : 'Fill in the source first')} onSave={save} onMessage={flash} />
          <button
            className={`btn-secondary btn-danger ${confirm.showsArmed('delete') ? 'btn-on' : ''}`}
            disabled={!s.picked}
            title="Delete the selected saved source"
            onClick={() => {
              if (!confirm.isArmed('delete')) return confirm.arm('delete');
              confirm.disarm();
              persist(s.saved.filter((x) => x.name !== s.picked));
              ci.set((x) => ({ ...x, picked: '' }));
              void flush();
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
            checked={!!current.aiRead}
            onChange={(on) => persist(s.saved.map((x) => (x.name === current.name ? { ...x, aiRead: on } : x)))}
            hint={
              current.aiRead
                ? `The assistant may read "${current.name}" (its runs, jobs and logs, secrets masked), wait for a run to end, and prepare a run, cancel or re-run for you to confirm.`
                : 'The assistant cannot read this source.'
            }
          />
        )}
        {current && (
          <EyeToggle
            key={current.name}
            name={current.name}
            checked={!!current.watch}
            onChange={async (on) => {
              persist(s.saved.map((x) => (x.name === current.name ? { ...x, watch: on } : x)));
              await flush();
            }}
          />
        )}
        {flashMsg && <div className="toast">{flashMsg}</div>}
        <Section title="Source">
          <div className="seg seg-sm" role="group" aria-label="Provider">
            {PROVIDERS.map(([id, label]) => (
              <button key={id} type="button" className={f.provider === id ? 'on' : ''} aria-pressed={f.provider === id} onClick={() => set('provider', id)}>
                {label}
              </button>
            ))}
          </div>
          <label htmlFor="ci-url">{f.provider === 'github' ? 'API URL (optional)' : f.provider === 'gitlab' ? 'URL (optional)' : 'URL'}</label>
          <input id="ci-url" className="mono" value={f.url} spellCheck={false} placeholder={urlHint[f.provider]} aria-invalid={!!urlProblem} onChange={(e) => set('url', e.target.value)} />
          {urlProblem && <div className="hint text-bad">{urlProblem}</div>}
          {f.provider !== 'jenkins' && (
            <>
              <label htmlFor="ci-project">{f.provider === 'github' ? 'Repository' : 'Project'}</label>
              <input
                id="ci-project"
                className="mono"
                value={f.project}
                spellCheck={false}
                placeholder={f.provider === 'github' ? 'owner/repo' : 'group/project'}
                onChange={(e) => set('project', e.target.value)}
              />
            </>
          )}
          {f.provider === 'jenkins' && (
            <>
              <label htmlFor="ci-user">User</label>
              <input id="ci-user" value={f.user} spellCheck={false} autoComplete="off" onChange={(e) => set('user', e.target.value)} />
            </>
          )}
          <label htmlFor="ci-token">{f.provider === 'github' ? 'Token' : f.provider === 'gitlab' ? 'Access token' : 'API token'}</label>
          <SecretField id="ci-token" value={f.token} secret onChange={(v) => set('token', v)} />
          <div className="hint">
            {f.provider === 'github'
              ? 'A fine-grained token with Actions: read and write on the repository (read only, to follow runs).'
              : f.provider === 'gitlab'
                ? 'A token with the api scope (read_api, to follow pipelines only).'
                : 'Your user and an API token from your Jenkins user page.'}{' '}
            Kept in the Keychain once saved.
          </div>
          <label htmlFor="ci-then">Then follow the rollout of</label>
          <select id="ci-then" value={f.then} onChange={(e) => set('then', e.target.value)}>
            <option value="">{targets.length ? 'Nothing (optional)' : 'No saved Deployments (save one under Kubernetes)'}</option>
            {targets.map((t) => (
              <option key={t.name} value={t.name}>
                {t.name}
              </option>
            ))}
          </select>
          <div className="hint">When a run started or opened here while it runs succeeds, Deploy switches to that Deployment's rollout.</div>
        </Section>
        <div className="action-bar">
          {s.connected ? (
            <button
              className="btn-secondary"
              onClick={() => {
                connGen++;
                ciGuard.drop('log');
                ciGuard.drop('inputs');
                ci.set((x) => ({ ...x, connected: null, connecting: false, runs: [], detail: null, run: null, job: null, watching: null, trigger: null }));
              }}
            >
              Disconnect
            </button>
          ) : (
            <button className="btn-primary" disabled={!ready} onClick={() => void connect({ ...f, name: s.picked || undefined })}>
              Connect
            </button>
          )}
          <span className="hint">{s.connecting ? 'Listing its pipelines…' : s.connected ? 'Pick a pipeline on the right.' : ready ? 'Lists its pipelines and their latest runs.' : 'Fill in the source first.'}</span>
        </div>
      </>
    );
  },

  Right() {
    const s = ci.use();
    const now = useNow(5000);
    const logBox = useRef<HTMLPreElement>(null);
    const [logFilter, setLogFilter] = useState('');
    const here = useRef<HTMLSpanElement>(null);
    // only while the pipelines are on screen: panels stay mounted, and a provider counts every call
    const shown = () => !document.hidden && !!here.current && !here.current.closest('[hidden]');
    // GitHub allows 5 000 calls an hour: a running run there is looked at less often
    const slow = s.connected?.provider === 'github';
    // the runs every 10 s (30 s on GitHub), the open run every 3 s (10 s) while it runs, its log
    // every 2 s (10 s) while it grows
    useEffect(() => {
      if (!s.connected || !s.pipeline) return;
      void loadRuns();
      const t = setInterval(() => shown() && void loadRuns(), slow ? 30_000 : 10_000);
      return () => clearInterval(t);
    }, [s.connected, s.pipeline, slow]);
    const runFinished = !!s.detail && FINISHED.has(s.detail.run.status);
    // a run followed to its end is looked at even when not on screen: its end hands over
    const following = !!s.watching;
    useEffect(() => {
      if (!s.run) return;
      void loadRun();
      if (runFinished) return;
      const t = setInterval(() => (shown() || following) && void loadRun(), slow ? 10_000 : 3000);
      return () => clearInterval(t);
    }, [s.run, runFinished, slow, following]);
    const jobDone = !!s.detail?.jobs.find((j) => j.id === s.job && FINISHED.has(j.status));
    useEffect(() => {
      if (!s.job) return;
      void loadLog(true);
      const t = setInterval(() => shown() && ci.get().log.more && void loadLog(), slow ? 10_000 : 2000);
      return () => clearInterval(t);
    }, [s.job, jobDone, slow]);
    // the log kept at its end while it grows, unless the user scrolled up
    useEffect(() => {
      const el = logBox.current;
      if (el && el.scrollHeight - el.scrollTop - el.clientHeight < 80) el.scrollTop = el.scrollHeight;
    }, [s.log.text]);
    const shownLog = useMemo(() => {
      if (!logFilter) return s.log.text;
      const f = logFilter.toLowerCase();
      return s.log.text
        .split('\n')
        .filter((l) => l.toLowerCase().includes(f))
        .join('\n');
    }, [s.log.text, logFilter]);

    if (!s.connected) {
      return (
        <>
          {s.error && (
            <div className="status bad">
              <span role="status">{s.error}</span>
            </div>
          )}
          <Empty
            title="No pipeline source"
            hint={
              <>
                Fill in a GitHub Actions repository, a GitLab project or a Jenkins server on the left and press <kbd>Connect</kbd>.
              </>
            }
          />
        </>
      );
    }
    const d = s.detail;
    const pipeline = s.pipelines.find((p) => p.id === s.pipeline);
    const ask = (a: CiAction) => askCi(a);
    const openTrigger = async () => {
      const source = src();
      if (!source) return;
      ci.set((x) => ({ ...x, trigger: { ref: '', refs: [], inputs: [], values: {}, extra: [], loading: true } }));
      const current = ciGuard.begin('inputs');
      const r = await post('/api/deploy/ci/inputs', { source, pipeline: s.pipeline });
      // another pipeline picked meanwhile: its form is not filled with this one's branch and inputs
      if (!current()) return;
      ci.set((x) =>
        x.trigger
          ? {
              ...x,
              trigger: r.ok
                ? {
                    ref: r.defaultRef ?? '',
                    refs: r.refs ?? [],
                    inputs: r.inputs ?? [],
                    // a choice or a yes/no shows a value, so it sends that value: its first, or no
                    values: Object.fromEntries(
                      (r.inputs ?? []).map((i: Input) => [
                        i.name,
                        i.default != null ? String(i.default) : i.kind === 'boolean' ? 'false' : i.kind === 'choice' && i.options?.length ? i.options[0] : '',
                      ]),
                    ),
                    extra: [],
                    loading: false,
                  }
                : { ...x.trigger, loading: false, error: r.error },
            }
          : x,
      );
    };
    return (
      <>
        <span ref={here} />
        {s.error && (
          <div className="status bad">
            <span role="status">{s.error}</span>
          </div>
        )}
        {s.notice && (
          <div className="status">
            <span role="status">{s.notice}</span>
            <button className="btn-ghost btn-sm" aria-label="Dismiss this notice" onClick={() => ci.set((x) => ({ ...x, notice: '' }))}>
              ×
            </button>
          </div>
        )}
        <div className="logs-bar">
          <select aria-label="Pipeline" value={s.pipeline} onChange={(e) => pickPipeline(e.target.value)}>
            {s.pipelines.length === 0 && <option value="">{s.connecting ? 'Listing pipelines…' : 'No pipelines found'}</option>}
            {s.pipelines.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
                {p.path ? ` (${p.path})` : ''}
              </option>
            ))}
          </select>
          <button className="btn-primary btn-sm" disabled={!s.pipeline} onClick={() => void openTrigger()}>
            Run…
          </button>
          <button className="btn-ghost btn-sm" disabled={!s.pipeline} onClick={() => void loadRuns()}>
            Refresh
          </button>
        </div>

        {s.trigger && (
          <div className="trigger-card mt-2" role="group" aria-label={`Run ${pipeline?.name ?? ''}`}>
            <div className="inline">
              <b className="grow">Run {pipeline?.name}</b>
              <button className="btn-ghost btn-sm" onClick={() => ci.set((x) => ({ ...x, trigger: null }))}>
                Close
              </button>
            </div>
            {s.trigger.loading && <div className="hint">Reading what it takes…</div>}
            {s.trigger.error && <div className="hint text-bad">{s.trigger.error}</div>}
            {!s.trigger.loading && !s.trigger.error && (
              <>
                {/* a Jenkins job has no branch to pick: its parameters say what it builds */}
                {s.connected.provider !== 'jenkins' && (
                  <>
                    <label htmlFor="ci-ref">Branch or tag</label>
                    <input
                      id="ci-ref"
                      className="mono"
                      list="ci-refs"
                      value={s.trigger.ref}
                      spellCheck={false}
                      onChange={(e) => ci.set((x) => (x.trigger ? { ...x, trigger: { ...x.trigger, ref: e.target.value } } : x))}
                    />
                    <datalist id="ci-refs">
                      {s.trigger.refs.map((r) => (
                        <option key={r} value={r} />
                      ))}
                    </datalist>
                  </>
                )}
                {s.trigger.inputs.map((i) => (
                  <div key={i.name}>
                    <label htmlFor={`ci-in-${i.name}`}>
                      {i.name}
                      {i.required ? ' *' : ''}
                    </label>
                    {i.kind === 'boolean' ? (
                      <select
                        id={`ci-in-${i.name}`}
                        value={s.trigger!.values[i.name] ?? ''}
                        onChange={(e) => ci.set((x) => (x.trigger ? { ...x, trigger: { ...x.trigger, values: { ...x.trigger.values, [i.name]: e.target.value } } } : x))}
                      >
                        <option value="true">true</option>
                        <option value="false">false</option>
                      </select>
                    ) : i.kind === 'choice' && i.options?.length ? (
                      <select
                        id={`ci-in-${i.name}`}
                        value={s.trigger!.values[i.name] ?? ''}
                        onChange={(e) => ci.set((x) => (x.trigger ? { ...x, trigger: { ...x.trigger, values: { ...x.trigger.values, [i.name]: e.target.value } } } : x))}
                      >
                        {i.options.map((o) => (
                          <option key={o} value={o}>
                            {o}
                          </option>
                        ))}
                      </select>
                    ) : (
                      <input
                        id={`ci-in-${i.name}`}
                        className="mono"
                        type={i.kind === 'password' ? 'password' : 'text'}
                        inputMode={i.kind === 'number' ? 'decimal' : undefined}
                        autoComplete="off"
                        value={s.trigger!.values[i.name] ?? ''}
                        onChange={(e) => ci.set((x) => (x.trigger ? { ...x, trigger: { ...x.trigger, values: { ...x.trigger.values, [i.name]: e.target.value } } } : x))}
                      />
                    )}
                    {i.description && <div className="hint">{i.description}</div>}
                  </div>
                ))}
                {s.connected.provider === 'gitlab' && <GitlabVariables />}
                <div className="action-bar">
                  <button
                    className="btn-primary"
                    disabled={(s.connected.provider !== 'jenkins' && !s.trigger.ref.trim()) || s.trigger.inputs.some((i) => i.required && !(s.trigger!.values[i.name] ?? '').trim())}
                    onClick={() =>
                      ask({
                        action: 'trigger',
                        ref: s.trigger!.ref.trim(),
                        // the pipeline's inputs as filled, then GitLab's named variables
                        inputs: Object.fromEntries([
                          ...Object.entries(s.trigger!.values).filter(([, v]) => v !== ''),
                          ...s.trigger!.extra.filter((e) => e.k.trim()).map((e) => [e.k.trim(), e.v] as [string, string]),
                        ]),
                      })
                    }
                  >
                    Review and run
                  </button>
                  <span className="hint">Asks you once more, then starts it.</span>
                </div>
              </>
            )}
          </div>
        )}

        <Section title="Runs">
          {s.runs.length === 0 ? (
            <div className="hint">{s.pipeline ? 'No runs yet.' : 'Pick a pipeline.'}</div>
          ) : (
            <div className="table-scroll">
              <table className="rtable data-table stack-table">
                <thead>
                  <tr>
                    <th>Run</th>
                    <th>Status</th>
                    <th>Branch</th>
                    <th>By</th>
                    <th>Started</th>
                    <th>Took</th>
                  </tr>
                </thead>
                <tbody>
                  {s.runs.map((r) => (
                    <tr key={r.id} className={`stack-row ${s.run === r.id ? 'row-current' : ''}`}>
                      <td>
                        <button type="button" className="pod-toggle" aria-pressed={s.run === r.id} onClick={() => openRun(r.id)}>
                          <span className="mono">#{r.number ?? r.id}</span> {r.title}
                        </button>
                      </td>
                      <td data-label="status">
                        <RunStatus status={r.status} />
                      </td>
                      <td className="mono cell-wrap" data-label="branch">
                        {r.branch}
                      </td>
                      <td className="cell-wrap" data-label="by">
                        {r.actor}
                      </td>
                      <td className="mono" data-label="started" title={r.started && r.started !== r.created ? `Queued ${ago(r.created, now)} ago` : undefined}>
                        {ago(r.started ?? r.created, now)}
                      </td>
                      <td className="mono" data-label="took">
                        {took(r.started ?? r.created, FINISHED.has(r.status) ? r.updated : null)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Section>

        {d && (
          <Section title={`Run #${d.run.number ?? d.run.id}`}>
            <div className="run-head">
              <RunStatus status={d.run.status} />
              <span className="grow">{d.run.title}</span>
              {!FINISHED.has(d.run.status) && (
                <button className="btn-secondary btn-sm" onClick={() => ask({ action: 'cancel', run: d.run.id })}>
                  Cancel
                </button>
              )}
              {FINISHED.has(d.run.status) && (
                <>
                  {d.run.status === 'failed' && s.connected.provider !== 'jenkins' && (
                    <button className="btn-secondary btn-sm" onClick={() => ask({ action: 'rerun', run: d.run.id, failedOnly: true })}>
                      Re-run failed jobs
                    </button>
                  )}
                  {s.connected.provider !== 'gitlab' && (
                    <button className="btn-secondary btn-sm" onClick={() => ask({ action: 'rerun', run: d.run.id, failedOnly: false })}>
                      {s.connected.provider === 'jenkins' ? 'Run again' : 'Re-run all'}
                    </button>
                  )}
                </>
              )}
            </div>
            <div className="faint mono">
              {d.run.branch}
              {d.run.sha && ` @ ${d.run.sha.slice(0, 8)}`}
              {d.run.actor && ` · ${d.run.actor}`}
              {d.run.event && ` · ${d.run.event}`}
              {(d.run.started ?? d.run.created) && ` · ${took(d.run.started ?? d.run.created, FINISHED.has(d.run.status) ? d.run.updated : null)}`}
            </div>
            {d.run.url && (
              <a
                className="btn-link run-link"
                href={d.run.url}
                target="_blank"
                rel="noreferrer"
                onClick={(e) => {
                  e.preventDefault();
                  openPage(d.run.url!);
                }}
              >
                Open in {s.connected.provider === 'github' ? 'GitHub' : s.connected.provider === 'gitlab' ? 'GitLab' : 'Jenkins'} ↗
              </a>
            )}
            {s.watching?.id === String(d.run.id) && !FINISHED.has(d.run.status) && (
              <div className="hint">Followed: you are told when it ends{s.connected.then ? `, and on success Deploy follows the rollout of ${s.connected.then}` : ''}.</div>
            )}
            <div className="jobs">
              {d.jobs.map((j) => (
                <div key={j.id} className={`job ${s.job === j.id ? 'job-open' : ''}`}>
                  <button type="button" className="job-head" aria-pressed={s.job === j.id} onClick={() => openJob(s.job === j.id ? null : j.id)}>
                    <RunStatus status={j.status} />
                    {j.stage && <span className="badge">{j.stage}</span>}
                    <span className="grow">{j.name}</span>
                    <span className="mono faint">{took(j.started, j.finished)}</span>
                  </button>
                  {s.job === j.id && j.steps && j.steps.length > 0 && (
                    <ol className="steps">
                      {j.steps.map((st, i) => (
                        <li key={i}>
                          <RunStatus status={st.status} /> {st.name} <span className="mono faint">{took(st.started, st.finished)}</span>
                        </li>
                      ))}
                    </ol>
                  )}
                </div>
              ))}
            </div>
            {s.job && (
              <div className="ci-log mt-2">
                <div className="logs-bar">
                  <input aria-label="Log lines with" placeholder="Lines with…" value={logFilter} spellCheck={false} onChange={(e) => setLogFilter(e.target.value)} />
                  <span className="hint m-0">{s.log.pending ?? (s.log.more ? 'Following…' : '')}</span>
                </div>
                <pre ref={logBox} className="ci-log-text" aria-label="Job log" tabIndex={0}>
                  {shownLog || (s.log.pending ? '' : 'No output yet.')}
                </pre>
              </div>
            )}
          </Section>
        )}
      </>
    );
  },

  Host({ mode, onShow, onHandOff }: { mode: Mode; onShow: () => void; onHandOff: (target: string, why: string) => void }) {
    const s = ci.use();
    // a run started or followed here: when it ends, say so, and on success hand over to the rollout
    const watched = s.watching?.armed && String(s.detail?.run.id) === s.watching.id ? s.detail!.run : null;
    useEffect(() => {
      if (!watched || !FINISHED.has(watched.status)) return;
      ci.set((x) => ({ ...x, watching: null }));
      const then = s.connected?.then;
      void post('/api/notify', { title: `Run #${watched.number ?? watched.id} ${watched.status}`, body: watched.title ?? '' });
      if (watched.status === 'success' && then) onHandOff(then, `Run #${watched.number ?? watched.id} succeeded: following the rollout of ${then}.`);
    }, [watched?.status]);
    usePrepared('ci', (tag, data) => {
      const c = ci.get().saved.find((x) => x.name === data.name);
      if (!c) return reportAiResult(tag, { sent: false, why: `there is no saved pipeline source named "${data.name}"` });
      onShow();
      const go = async () => {
        if (!sameSrc(src(), srcOf(c))) {
          const failed = await connect({ ...c });
          // the source could not be reached: nothing to confirm, and the assistant hears why
          if (failed) return reportAiResult(tag, { sent: false, why: `"${c.name}" could not be opened: ${forAssistant(failed, [c.token, c.url])}` });
        }
        // another pipeline: its own runs, not the last one's under a confirmation
        if (data.pipeline && String(data.pipeline) !== ci.get().pipeline) {
          pickPipeline(String(data.pipeline));
          await loadRuns();
        }
        const action: CiAction =
          data.action === 'trigger'
            ? { action: 'trigger', ref: String(data.ref ?? ''), inputs: data.inputs ?? {} }
            : data.action === 'cancel'
              ? { action: 'cancel', run: String(data.run) }
              : // GitLab re-runs only what failed or was cancelled: what is shown says so
                { action: 'rerun', run: String(data.run), failedOnly: c.provider === 'gitlab' || !!data.failedOnly };
        const before = ci.get().confirm;
        if (before?.tag) reportAiResult(before.tag, { sent: false, why: 'the assistant prepared another change before this one was answered' });
        ci.set((x) => ({ ...x, picked: c.name, form: { ...CI_BLANK, ...c } }));
        askCi(action, { tag, note: tag.note });
      };
      void go();
    });
    const c = s.confirm;
    if (!c || mode !== 'ci') return null;
    // production by any name it goes by: the pipeline's, the branch's, an input's value
    const prod =
      looksProd(c.pipelineName) ||
      (c.action === 'trigger' ? looksProd(c.ref) || Object.values(c.inputs).some((v) => looksProd(v)) : looksProd(c.about?.branch ?? ''));
    const a = c.action === 'trigger' ? null : c.about;
    return (
      <ConfirmChange
        title={`${ciDescribe(c, a)}?`}
        where={`${c.sourceLabel} · ${c.pipelineName}`}
        prod={prod}
        note={c.note}
        confirm={c.action === 'trigger' ? 'Run it' : c.action === 'cancel' ? 'Cancel the run' : 'Re-run'}
        busy={s.busy}
        ready={!c.problem && !c.checking && (c.action === 'trigger' || !!a)}
        error={s.confirmError || c.problem}
        onConfirm={() => void ciRunConfirmed()}
        onCancel={ciCancelConfirm}
      >
        {c.action !== 'trigger' &&
          (a ? (
            <dl className="confirm-inputs">
              <dt>Run</dt>
              <dd>
                <span className="mono">#{a.number ?? a.id}</span> {a.title}
              </dd>
              {a.branch && (
                <>
                  <dt>Branch</dt>
                  <dd className={`mono ${looksProd(a.branch) ? 'text-bad' : ''}`}>
                    {a.branch}
                    {a.sha && <span className="faint"> @ {a.sha.slice(0, 8)}</span>}
                  </dd>
                </>
              )}
              <dt>Status</dt>
              <dd>
                <RunStatus status={a.status} />
              </dd>
              {a.actor && (
                <>
                  <dt>Started by</dt>
                  <dd>{a.actor}</dd>
                </>
              )}
            </dl>
          ) : (
            !c.problem && <p className="confirm-what">Reading run {c.run}…</p>
          ))}
        {c.caution && <p className="confirm-what text-warn">{c.caution}</p>}
        {c.action === 'trigger' && c.checking && <p className="confirm-what">Checking what the pipeline takes…</p>}
        {c.action === 'trigger' && !c.kindsKnown && !c.checking && Object.keys(c.inputs).length > 0 && (
          <button
            className={`btn-ghost btn-sm confirm-reveal ${c.reveal ? 'btn-on' : ''}`}
            aria-pressed={!!c.reveal}
            onClick={() => ci.set((x) => (x.confirm ? { ...x, confirm: { ...x.confirm, reveal: !x.confirm.reveal } } : x))}
            title="Its input kinds could not be read, so any value may be a password"
          >
            {c.reveal ? 'Hide values' : 'Show values'}
          </button>
        )}
        {c.action === 'trigger' && (
          <dl className="confirm-inputs">
            {c.ref && (
              <>
                <dt>Branch or tag</dt>
                <dd className="mono">{c.ref}</dd>
              </>
            )}
            {Object.entries(c.inputs).map(([k, v]) => (
              <div key={k}>
                <dt>{k}</dt>
                <dd className={`mono ${looksProd(v) ? 'text-bad' : ''}`}>{c.kinds[k] === 'password' || (!c.kindsKnown && !c.reveal) ? MASK : v}</dd>
              </div>
            ))}
          </dl>
        )}
        {c.action === 'cancel' && <p className="confirm-what">The run stops where it is; jobs already done stay done.</p>}
        {c.action === 'rerun' && (
          <p className="confirm-what">
            {c.source.provider === 'jenkins'
              ? 'The job runs again with that build’s parameters (a password parameter takes its default), on what the job is set to build now: not necessarily the same commit.'
              : c.source.provider === 'gitlab'
                ? 'Its failed and cancelled jobs run again (GitLab’s retry), with the same commit and variables; the jobs that passed are kept.'
                : c.failedOnly
                  ? 'The jobs that failed run again, with the same commit and inputs.'
                  : 'The whole run again, with the same commit and inputs.'}
          </p>
        )}
      </ConfirmChange>
    );
  },
};

/** GitLab takes any variables: name and value rows (each with its own id, so two rows may share
 *  a name or have none while being typed), sent with the trigger's inputs. */
let rowSeq = 0;
function GitlabVariables() {
  const s = ci.use();
  const t = s.trigger;
  if (!t) return null;
  const setRows = (extra: { id: number; k: string; v: string }[]) => ci.set((x) => (x.trigger ? { ...x, trigger: { ...x.trigger, extra } } : x));
  const names = t.extra.map((e) => e.k.trim()).filter(Boolean);
  const twice = names.filter((n, i) => names.indexOf(n) !== i);
  return (
    <>
      <label>Variables</label>
      {t.extra.map((e, i) => (
        <div key={e.id} className="row mt-1" data-ai-row="">
          <input
            aria-label={`Variable ${i + 1} name`}
            className="mono"
            value={e.k}
            spellCheck={false}
            placeholder="NAME"
            onChange={(ev) => setRows(t.extra.map((x) => (x.id === e.id ? { ...x, k: ev.target.value } : x)))}
          />
          <input
            aria-label={`Variable ${i + 1} value`}
            className="mono"
            value={e.v}
            spellCheck={false}
            placeholder="value"
            onChange={(ev) => setRows(t.extra.map((x) => (x.id === e.id ? { ...x, v: ev.target.value } : x)))}
          />
          <button className="btn-ghost btn-sm" aria-label={`Remove variable ${e.k || i + 1}`} onClick={() => setRows(t.extra.filter((x) => x.id !== e.id))}>
            ×
          </button>
        </div>
      ))}
      {twice.length > 0 && <div className="hint text-warn">{[...new Set(twice)].join(', ')} is named twice: the last one is sent.</div>}
      <button className="btn-ghost btn-sm mt-1" onClick={() => setRows([...t.extra, { id: ++rowSeq, k: '', v: '' }])}>
        Add a variable
      </button>
    </>
  );
}

function RunStatus({ status }: { status: string }) {
  const [mark, cls] =
    status === 'success'
      ? ['✓', 'text-ok']
      : status === 'failed'
        ? ['✕', 'text-bad']
        : status === 'running'
          ? ['●', 'text-warn run-live']
          : status === 'queued'
            ? ['○', 'faint']
            : status === 'cancelled'
              ? ['⊘', 'faint']
              : ['–', 'faint'];
  return (
    <span className={`run-status ${cls}`}>
      <span aria-hidden>{mark}</span> {status}
    </span>
  );
}
