import { useEffect, useRef, useState, type ReactNode } from 'react';

/** Where a Deployment is: the kubeconfig file (empty: `~/.kube/config`), its context, the
 *  namespace and the Deployment's name. */
export interface KubeTarget {
  kubeconfig: string;
  context: string;
  namespace: string;
  deployment: string;
}

export const BLANK_TARGET: KubeTarget = { kubeconfig: '', context: '', namespace: '', deployment: '' };

export interface DeploymentRow {
  name: string;
  replicas: number;
  ready: number;
  state: string;
  why: string;
}

export const post = (path: string, body: unknown) =>
  fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) })
    .then((r) => r.json())
    .catch((e) => ({ ok: false, error: `Conduit's server did not answer (${e?.message ?? e})` }));

/** A context whose name says production (`prod`, `production`, `prd`, `live` as a word of it):
 *  its changes are shown in red. A name is all Conduit has to go on, so this is a reminder, not
 *  a guard. */
export function looksProd(context: string): boolean {
  return /(^|[^a-z0-9])(prod|production|prd|live)([^a-z0-9]|$)/i.test(context);
}

/** Whether anything that names a Deployment says production: its context, namespace, its own
 *  name, or the kubeconfig file's name (`~/.kube/prod.yaml`; its folders are not read, so a home
 *  folder called `live` does not count). */
export function targetProd(t: KubeTarget): boolean {
  const file = t.kubeconfig.trim().split('/').pop() ?? '';
  return [t.context, t.namespace, t.deployment, file].some((x) => looksProd(x.trim()));
}

/** The contexts of a kubeconfig, and the namespaces and Deployments of the one chosen, loaded as
 *  each is filled in. A list the account may not read leaves the field free to type in. */
export function useKubeLists(t: KubeTarget) {
  const [contexts, setContexts] = useState<{ name: string; namespace?: string | null }[]>([]);
  const [current, setCurrent] = useState<string | null>(null);
  const [namespaces, setNamespaces] = useState<string[]>([]);
  const [deployments, setDeployments] = useState<DeploymentRow[]>([]);
  const [error, setError] = useState<{ contexts?: string; namespaces?: string; deployments?: string }>({});
  // each list its own: one that comes back does not say another has
  const [loading, setLoadingAll] = useState<{ contexts?: boolean; namespaces?: boolean; deployments?: boolean }>({});
  const setLoading = (k: 'contexts' | 'namespaces' | 'deployments', on: boolean) => setLoadingAll((l) => ({ ...l, [k]: on }));
  const [again, setAgain] = useState(0);

  useEffect(() => {
    let live = true;
    const id = setTimeout(() => {
      setLoading('contexts', true);
      void post('/api/deploy/k8s/contexts', { kubeconfig: t.kubeconfig }).then((r) => {
        if (!live) return;
        setLoading('contexts', false);
        setContexts(r.ok ? r.contexts : []);
        setCurrent(r.ok ? r.current : null);
        setError((e) => ({ ...e, contexts: r.ok ? undefined : r.error }));
      });
    }, 300);
    return () => {
      live = false;
      clearTimeout(id);
      setLoading('contexts', false);
    };
  }, [t.kubeconfig, again]);

  useEffect(() => {
    setNamespaces([]);
    if (!t.context) return;
    let live = true;
    // after typing pauses, as the others: a kubeconfig path typed letter by letter lists once
    const id = setTimeout(() => {
      setLoading('namespaces', true);
      void post('/api/deploy/k8s/namespaces', { kubeconfig: t.kubeconfig, context: t.context }).then((r) => {
        if (!live) return;
        setLoading('namespaces', false);
        setNamespaces(r.ok ? r.namespaces : []);
        setError((e) => ({ ...e, namespaces: r.ok ? undefined : r.error }));
      });
    }, 300);
    return () => {
      live = false;
      clearTimeout(id);
      setLoading('namespaces', false);
    };
  }, [t.kubeconfig, t.context, again]);

  useEffect(() => {
    setDeployments([]);
    if (!t.context || !t.namespace.trim()) return;
    let live = true;
    const id = setTimeout(() => {
      setLoading('deployments', true);
      void post('/api/deploy/k8s/deployments', { kubeconfig: t.kubeconfig, context: t.context, namespace: t.namespace.trim() }).then((r) => {
        if (!live) return;
        setLoading('deployments', false);
        setDeployments(r.ok ? r.deployments : []);
        setError((e) => ({ ...e, deployments: r.ok ? undefined : r.error }));
      });
    }, 300);
    return () => {
      live = false;
      clearTimeout(id);
      setLoading('deployments', false);
    };
  }, [t.kubeconfig, t.context, t.namespace, again]);

  return { contexts, current, namespaces, deployments, error, loading, reload: () => setAgain((n) => n + 1) };
}

/** The fields that name a Deployment: kubeconfig, context, namespace, and (unless `deployment` is
 *  false) the Deployment, each offering what the cluster lists. */
export function KubeFields({
  value,
  onChange,
  id,
  deployment = true,
  deploymentOptional = false,
  onEnter,
  live = false,
}: {
  value: KubeTarget;
  onChange: (next: KubeTarget) => void;
  id: string;
  deployment?: boolean;
  /** the Deployment may be left empty (a pod is named instead) */
  deploymentOptional?: boolean;
  onEnter?: () => void;
  /** the Deployment is followed live elsewhere: its listed state here would only be older */
  live?: boolean;
}) {
  const lists = useKubeLists(value);
  const set = (k: keyof KubeTarget, v: string) => onChange({ ...value, [k]: v });
  // a new context brings its own namespace, when the kubeconfig names one
  const pickContext = (name: string) => {
    const ns = lists.contexts.find((c) => c.name === name)?.namespace;
    onChange({ ...value, context: name, namespace: value.namespace || ns || 'default', deployment: '' });
  };
  // the kubeconfig's current context, until one is chosen
  const chose = useRef(false);
  useEffect(() => {
    if (!chose.current && !value.context && lists.current && lists.contexts.some((c) => c.name === lists.current)) pickContext(lists.current);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lists.current, lists.contexts]);
  const enter = (e: React.KeyboardEvent) => e.key === 'Enter' && onEnter?.();
  const chosen = lists.deployments.find((d) => d.name === value.deployment);
  return (
    <>
      <label htmlFor={`${id}-kubeconfig`}>Kubeconfig</label>
      <input
        id={`${id}-kubeconfig`}
        className="mono"
        value={value.kubeconfig}
        spellCheck={false}
        placeholder="~/.kube/config"
        title="The kubeconfig file; empty: ~/.kube/config"
        onChange={(e) => set('kubeconfig', e.target.value)}
      />
      {lists.error.contexts && <div className="hint text-bad">{lists.error.contexts}</div>}
      <label htmlFor={`${id}-context`}>Context</label>
      <div className="inline">
        <select
          id={`${id}-context`}
          className="grow"
          value={value.context}
          onChange={(e) => {
            chose.current = true;
            pickContext(e.target.value);
          }}
        >
          <option value="">{lists.contexts.length ? 'Pick a context…' : lists.loading.contexts ? 'Reading the kubeconfig…' : 'No contexts in this kubeconfig'}</option>
          {lists.contexts.map((c) => (
            <option key={c.name} value={c.name}>
              {c.name}
              {c.name === lists.current ? ' (current)' : ''}
            </option>
          ))}
        </select>
        <button type="button" className="btn-ghost btn-sm" title="Read the kubeconfig and the cluster's lists again" onClick={lists.reload}>
          Reload
        </button>
      </div>
      {targetProd(value) && (
        <div className="hint text-bad" role="note">
          {looksProd(value.context) ? "This context's name says production." : 'Its namespace, name or kubeconfig file says production.'}
        </div>
      )}
      <label htmlFor={`${id}-namespace`}>Namespace</label>
      <input
        id={`${id}-namespace`}
        className="mono"
        list={`${id}-namespaces`}
        value={value.namespace}
        spellCheck={false}
        disabled={!value.context}
        placeholder={value.context ? (lists.loading.namespaces ? 'Listing…' : 'default') : 'Pick a context first'}
        onChange={(e) => onChange({ ...value, namespace: e.target.value, deployment: '' })}
        onKeyDown={enter}
      />
      <datalist id={`${id}-namespaces`}>
        {lists.namespaces.map((n) => (
          <option key={n} value={n} />
        ))}
      </datalist>
      {lists.error.namespaces && value.context && <div className="hint">The namespaces could not be listed ({lists.error.namespaces}); type the one you use.</div>}
      {deployment && (
        <>
          <label htmlFor={`${id}-deployment`}>Deployment{deploymentOptional ? ' (or a pod below)' : ''}</label>
          <input
            id={`${id}-deployment`}
            className="mono"
            list={`${id}-deployments`}
            value={value.deployment}
            spellCheck={false}
            disabled={!value.namespace.trim()}
            placeholder={lists.loading.deployments ? 'Listing…' : lists.deployments.length ? 'Pick or type its name' : 'Its name'}
            onChange={(e) => set('deployment', e.target.value)}
            onKeyDown={enter}
          />
          <datalist id={`${id}-deployments`}>
            {lists.deployments.map((d) => (
              <option key={d.name} value={d.name}>
                {`${d.ready}/${d.replicas} ready · ${d.state}`}
              </option>
            ))}
          </datalist>
          {chosen && !live && (
            <div className="hint">
              {chosen.ready}/{chosen.replicas} ready · <StateText state={chosen.state} /> {chosen.why}
            </div>
          )}
          {lists.error.deployments && value.namespace.trim() && <div className="hint">The Deployments could not be listed ({lists.error.deployments}); type its name.</div>}
        </>
      )}
    </>
  );
}

/** A rollout's state in its colour. */
export function StateText({ state }: { state: string }) {
  const cls = state === 'complete' ? 'text-ok' : state === 'failed' ? 'text-bad' : state === 'paused' ? 'faint' : 'text-warn';
  return <span className={`state-word ${cls}`}>{state}</span>;
}

/** A confirmation of a change to something running: what, where (production in red), the
 *  assistant's note when it asked for it, and the one button that does it. Cancel has the focus,
 *  so an Enter pressed by habit does nothing; Esc cancels. */
export function ConfirmChange({
  title,
  where,
  prod,
  children,
  note,
  confirm,
  busy,
  ready = true,
  error,
  onConfirm,
  onCancel,
}: {
  title: string;
  where: string;
  prod: boolean;
  children?: ReactNode;
  note?: string | null;
  confirm: string;
  busy?: boolean;
  /** false while what it is about is still being read: nothing to confirm yet */
  ready?: boolean;
  error?: string;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const latest = useRef({ busy, onCancel });
  latest.current = { busy, onCancel };
  useEffect(() => {
    cancel.current?.focus();
    const keys = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !latest.current.busy) latest.current.onCancel();
      // the keyboard stays in the dialog: Tab and Shift+Tab go round its controls
      if (e.key !== 'Tab' || !box.current) return;
      const all = [...box.current.querySelectorAll<HTMLElement>('button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), [tabindex]:not([tabindex="-1"])')];
      if (!all.length) return;
      const at = all.indexOf(document.activeElement as HTMLElement);
      const next = at < 0 ? 0 : (at + (e.shiftKey ? all.length - 1 : 1)) % all.length;
      e.preventDefault();
      all[next].focus();
    };
    window.addEventListener('keydown', keys);
    return () => window.removeEventListener('keydown', keys);
  }, []);
  return (
    <div className="modal" onClick={() => !busy && onCancel()}>
      <div ref={box} className={`modal-box confirm-box ${prod ? 'confirm-prod' : ''}`} role="alertdialog" aria-modal="true" aria-label={title} onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <span className="out-title">{title}</span>
        </div>
        {note && <div className="ai-note">Prepared by the AI assistant: {note}</div>}
        <div className={`confirm-where mono ${prod ? 'text-bad' : ''}`}>
          {prod && <span className="badge badge-bad">production</span>} {where}
        </div>
        {children}
        {error && (
          <div className="status bad mt-2">
            <span role="status">{error}</span>
          </div>
        )}
        <div className="confirm-actions">
          <button ref={cancel} className="btn-secondary" disabled={busy} onClick={onCancel}>
            Cancel
          </button>
          <button className={prod ? 'btn-primary btn-danger-solid' : 'btn-primary'} disabled={busy || !ready} onClick={onConfirm}>
            {busy ? 'Working…' : confirm}
          </button>
        </div>
      </div>
    </div>
  );
}
