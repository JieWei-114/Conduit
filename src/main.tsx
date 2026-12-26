import React from 'react';
import { createRoot } from 'react-dom/client';
import App from './App';
import { RESET_FLAG, reportNotice, reportSaved, reportSaveFailed } from './lib/storeStatus';
import { flushPending, isDiscarded, onDiscard } from './components/ui';
import './style.css';

/** What stays in the webview's own storage on disk: the theme (index.html applies it before
 *  anything loads) and whether the welcome was seen. Everything else, secrets included, lives in
 *  memory only, filled from the server at start: the server keeps the data, and its secrets in the
 *  Keychain, so nothing secret is left in the webview's files. */
const ON_DISK = new Set(['conduit.theme.v1', 'conduit.welcomed.v1']);

/** `localStorage` replaced by one in memory that writes only the `ON_DISK` keys through. What an
 *  earlier Conduit left in the webview's storage is removed from disk. */
function keepStorageInMemory() {
  let disk: Storage;
  try {
    disk = window.localStorage;
    for (let i = disk.length - 1; i >= 0; i--) {
      const k = disk.key(i);
      if (k !== null && !ON_DISK.has(k)) disk.removeItem(k);
    }
  } catch {
    return; // no storage at all: nothing on disk to keep out
  }
  const mem = new Map<string, string>();
  for (const k of ON_DISK) {
    const v = disk.getItem(k);
    if (v !== null) mem.set(k, v);
  }
  const storage: Storage = {
    get length() {
      return mem.size;
    },
    key: (i: number) => [...mem.keys()][i] ?? null,
    getItem: (k: string) => mem.get(k) ?? null,
    setItem: (k: string, v: string) => {
      const value = String(v);
      mem.set(k, value);
      if (ON_DISK.has(k)) disk.setItem(k, value);
    },
    removeItem: (k: string) => {
      mem.delete(k);
      if (ON_DISK.has(k)) disk.removeItem(k);
    },
    clear: () => {
      mem.clear();
      for (const k of ON_DISK) disk.removeItem(k);
    },
  };
  Object.defineProperty(window, 'localStorage', { value: storage, configurable: true });
}

/** The reset asked for before this load, if one was: the saved data deleted (the Keychain's
 *  secrets with it) and what this window keeps on disk cleared. Why it is not complete, if not. */
async function resetIfAsked(): Promise<string> {
  try {
    if (!sessionStorage.getItem(RESET_FLAG)) return '';
    sessionStorage.removeItem(RESET_FLAG);
  } catch {
    return '';
  }
  localStorage.clear();
  const wiped = await fetch('/api/store', { method: 'DELETE' })
    .then((r) => r.json())
    .catch((e) => ({ ok: false, error: `Conduit's server did not answer (${e?.message ?? e})` }));
  return wiped?.ok ? '' : `The saved data (conduit-data.json) could not be deleted, so the reset is not complete: ${wiped?.error ?? 'unknown error'}`;
}

/** localStorage is hydrated from the server's store on boot and mirrored back to it on every write.
 *  Every save writes the whole of localStorage over the file, so when the file could not be loaded
 *  whole, nothing is saved this launch: a partial copy would otherwise replace the full file. */
async function boot() {
  keepStorageInMemory();
  const resetFailed = await resetIfAsked();
  let blocked = '';
  try {
    const r = await fetch('/api/store');
    const text = await r.text();
    let blob: unknown;
    try {
      blob = JSON.parse(text);
    } catch {
      blob = null;
    }
    if (!r.ok || !blob || typeof blob !== 'object') {
      blocked = (blob as { error?: string } | null)?.error ?? `the server answered ${r.status} ${r.statusText}`.trim();
    } else {
      const warning = r.headers.get('x-conduit-store-warning');
      if (warning) reportNotice(warning);
      // The file is the whole truth: a key it lacks was deleted. Without this, a key left in this
      // window's storage from an earlier run (each port has its own) would come back on the next
      // save, a deleted connection and its secret with it.
      localStorage.clear();
      for (const [k, v] of Object.entries(blob as Record<string, unknown>)) {
        if (typeof v !== 'string') continue;
        try {
          localStorage.setItem(k, v);
        } catch {
          const mb = (new Blob([text]).size / 1e6).toFixed(1);
          blocked = `the saved data file (${mb} MB) is larger than this window can hold, so it is left as it is. Move it aside to start fresh, or remove large saved items from it.`;
          break;
        }
      }
    }
  } catch (e) {
    blocked = `Conduit's server did not answer (${(e as Error)?.message ?? e})`;
  }
  // The banner already says nothing is being saved; the reason says what to do.
  if (blocked) reportSaveFailed(blocked, () => location.reload());
  if (resetFailed) reportNotice(resetFailed);

  // index.html applies the cached theme early; the stored one only settles here, after hydration
  const savedTheme = localStorage.getItem('conduit.theme.v1');
  if (savedTheme === 'light' || savedTheme === 'dark')
    document.documentElement.setAttribute('data-theme', savedTheme);
  else document.documentElement.removeAttribute('data-theme');

  const origSet = localStorage.setItem.bind(localStorage);
  const origRemove = localStorage.removeItem.bind(localStorage);
  const KEEPALIVE_MAX = 60_000;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let lastSaved = '';
  let inflight: { body: string; done: Promise<void> } | null = null;
  // Saves are numbered, so that one that arrives after a later one does not undo it. `unsaved`:
  // each key written since, with the number of the last save begun by then.
  const page = `${Date.now()}-${Math.random()}`;
  let begun = 0;
  const unsaved = new Map<string, number>();

  const snapshot = () => {
    const all: Record<string, string> = {};
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i)!;
      all[k] = localStorage.getItem(k)!;
    }
    return JSON.stringify(all);
  };

  const puts = new Set<Promise<void>>();
  const put = (body: string, flushId?: number): Promise<void> => {
    const p = send(body, flushId).finally(() => puts.delete(p));
    puts.add(p);
    return p;
  };

  const send = (body: string, flushId?: number): Promise<void> => {
    const nth = ++begun;
    // nothing is saved this launch; a flush from the desktop shell is answered at once so closing
    // the window does not wait for a save that will never come
    if (blocked)
      return flushId ? fetch(`/api/store/flushed?flush=${flushId}`, { method: 'POST' }).then(() => undefined, () => undefined) : Promise.resolve();
    return fetch(`/api/store?page=${page}&nth=${nth}${flushId ? `&flush=${flushId}` : ''}`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body,
      keepalive: new Blob([body]).size < KEEPALIVE_MAX,
    })
      .then(async (r) => {
        if (r.status === 413)
          return reportSaveFailed(
            'the saved data is too large for the server to accept; clear some history and try again',
            saveSoon,
          );
        const j = r.ok ? await r.json().catch(() => null) : null;
        if (j?.ok) {
          lastSaved = body;
          for (const [k, after] of unsaved) if (after < nth) unsaved.delete(k);
          reportSaved();
        } else reportSaveFailed(j?.error ?? `the server answered ${r.status} ${r.statusText}`.trim(), saveSoon);
      })
      .catch((e) => reportSaveFailed(`Conduit's server did not answer (${e?.message ?? e})`, saveSoon));
  };

  const saveNow = (flushId?: number): Promise<void> => {
    if (isDiscarded()) return Promise.resolve();
    flushPending();
    clearTimeout(timer);
    timer = undefined;
    const body = snapshot();
    if (!flushId && body === lastSaved) return Promise.resolve();
    if (!flushId && inflight?.body === body) return inflight.done;
    const done = put(body, flushId).finally(() => {
      if (inflight?.done === done) inflight = null;
    });
    inflight = { body, done };
    return done;
  };

  function saveSoon() {
    if (isDiscarded()) return;
    clearTimeout(timer);
    timer = setTimeout(() => {
      timer = undefined;
      put(snapshot());
    }, 400);
  }

  onDiscard(() => {
    clearTimeout(timer);
    timer = undefined;
    return Promise.all(puts).then(() => undefined);
  });

  localStorage.setItem = (k, v) => {
    if (isDiscarded()) return;
    origSet(k, v);
    unsaved.set(k, begun);
    saveSoon();
  };
  localStorage.removeItem = (k) => {
    if (isDiscarded()) return;
    origRemove(k);
    unsaved.set(k, begun);
    saveSoon();
  };

  (window as unknown as { __conduitFlush: (id?: number) => Promise<void> }).__conduitFlush = saveNow;
  // A beacon is still delivered after the page is gone, which a fetch is not guaranteed to be. The
  // browser takes only 64 KB of them, so it carries what is not saved yet (null: removed), not all.
  const beacon = () => {
    if (blocked || isDiscarded() || typeof navigator.sendBeacon !== 'function') return;
    flushPending();
    if (!unsaved.size) return;
    const body = JSON.stringify(Object.fromEntries([...unsaved.keys()].map((k) => [k, localStorage.getItem(k)])));
    try {
      navigator.sendBeacon(`/api/store?page=${page}&nth=${++begun}`, new Blob([body], { type: 'application/json' }));
    } catch {
      /* the PUT below still runs */
    }
  };
  const leaving = () => {
    beacon();
    void saveNow();
  };
  window.addEventListener('pagehide', leaving);
  window.addEventListener('beforeunload', () => void saveNow());
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') leaving();
  });

  createRoot(document.getElementById('root')!).render(
    <React.StrictMode>
      <App />
    </React.StrictMode>,
  );
}

boot();
