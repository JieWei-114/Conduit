/** The window's own shortcuts: ⌘K (Go to…) and ⌘1 to ⌘0 (the first ten panels). */

type Keys = Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey'>;

/** What a key press asks of the window: `'goto'`, a panel's place (0 to 9), or null for nothing.
 *  On a Mac only ⌘ counts: Ctrl+K there deletes to the end of the line in a text field. While a
 *  dialog is open none does, so what it covers does not change under it; ⌘K still closes the
 *  Go to… it opened. */
export function windowShortcut(e: Keys, on: { mac: boolean; dialog: 'none' | 'goto' | 'other' }): 'goto' | number | null {
  const mod = on.mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (!mod || e.altKey || e.shiftKey || on.dialog === 'other') return null;
  if (e.key.toLowerCase() === 'k') return 'goto';
  if (on.dialog !== 'none' || !/^\d$/.test(e.key)) return null;
  return e.key === '0' ? 9 : Number(e.key) - 1;
}

/** The dialog on screen now: Go to…, another, or none. One in a panel not shown does not count. */
export function openDialog(): 'none' | 'goto' | 'other' {
  const shown = [...document.querySelectorAll('[role="dialog"], [role="alertdialog"]')].filter((d) => !d.closest('[hidden]'));
  if (!shown.length) return 'none';
  return shown.every((d) => d.classList.contains('switcher-box')) ? 'goto' : 'other';
}
