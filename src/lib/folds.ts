import { useSyncExternalStore } from 'react';

/** What the user folded away (a list of names, one side of a panel), kept for the next start.
 *  One store: two places that show the same fold follow each other. */
const LS = 'conduit.folds.v1';

function read(): Record<string, string> {
  try {
    const v = JSON.parse(localStorage.getItem(LS) ?? '{}');
    return v && typeof v === 'object' && !Array.isArray(v) ? v : {};
  } catch {
    return {};
  }
}

/** Read at the first use, not as this file loads: the saved data is put in place only after that. */
let kept: Record<string, string> | null = null;
const now = () => (kept ??= read());
const listeners = new Set<() => void>();

export function setFold(key: string, value: string): void {
  if (foldOf(key) === value) return;
  const folds = { ...now(), [key]: value };
  if (!value) delete folds[key];
  kept = folds;
  try {
    localStorage.setItem(LS, JSON.stringify(folds));
  } catch {
    /* kept for this visit only */
  }
  listeners.forEach((l) => l());
}

export const foldOf = (key: string) => now()[key] ?? '';

/** How `key` is folded ('' for not at all), and a way to change it. */
export function useFold(key: string): [string, (value: string) => void] {
  const value = useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => foldOf(key),
  );
  return [value, (v) => setFold(key, v)];
}

const SHOW = 'conduit:unfold';

/** Brings back the folded side `el` is in; a whole panel's `.layout` brings back both. */
export const unfoldFor = (el: Element) => el.dispatchEvent(new CustomEvent(SHOW, { bubbles: true }));
export const onUnfold = (root: Element, show: (at: Element) => void) => {
  const on = (e: Event) => show(e.target as Element);
  root.addEventListener(SHOW, on);
  return () => root.removeEventListener(SHOW, on);
};
