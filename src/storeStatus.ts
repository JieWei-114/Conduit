import { useSyncExternalStore } from 'react';

let failure = '';
let retry: (() => void) | null = null;
const listeners = new Set<() => void>();
const notify = () => listeners.forEach((l) => l());

export function reportSaveFailed(message: string, again: () => void) {
  failure = message;
  retry = again;
  notify();
}

export function reportSaved() {
  if (!failure) return;
  failure = '';
  notify();
}

export function useStoreFailure(): { failure: string; retry: () => void } {
  const message = useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => failure,
  );
  return { failure: message, retry: () => retry?.() };
}

// A note about the settings file the user should read once (it was moved aside, say); unlike a
// failure it does not stop saving, and it stays until dismissed.
let notice = '';
const noticeListeners = new Set<() => void>();

export function reportNotice(message: string) {
  notice = message;
  noticeListeners.forEach((l) => l());
}

export function useStoreNotice(): { notice: string; dismiss: () => void } {
  const message = useSyncExternalStore(
    (l) => {
      noticeListeners.add(l);
      return () => noticeListeners.delete(l);
    },
    () => notice,
  );
  return { notice: message, dismiss: () => reportNotice('') };
}

/** Set by Settings' Reset data just before the window reloads: the wipe happens on the way back
 *  up, before anything loads, so nothing still running in the old page (a command, a follow, a
 *  stream, a save) is left to write after it. Kept in the webview's session storage: it lasts
 *  through the reload and nothing else. */
export const RESET_FLAG = 'conduit.reset.v1';
