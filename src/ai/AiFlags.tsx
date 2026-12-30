// Fields the AI assistant marks for the user to fill: in any panel, named as the panel shows them
// (a label, a placeholder, a row's name). A marked field is drawn red with the assistant's note;
// typing in it takes the mark off. Marks are kept with the window's other data.

import { unfoldFor } from '../lib/folds';
import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react';
import { createPortal } from 'react-dom';

interface Flag {
  /** the panel, as its tab reads ("HTTP", "Metrics") */
  panel: string;
  field: string;
  note: string;
  /** only inside the part of the panel marked `data-ai-scope` with this (one of its request tabs) */
  scope?: string;
}

const KEY = 'conduit.ai.flags.v1';
let flags: Flag[] = [];
let loaded = false;
const listeners = new Set<() => void>();

function load() {
  if (loaded) return;
  loaded = true;
  try {
    const v = JSON.parse(localStorage.getItem(KEY) ?? '[]');
    if (Array.isArray(v)) flags = v;
  } catch {
    /* none kept */
  }
}

function set(next: Flag[]) {
  flags = next;
  try {
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    /* kept for this run only */
  }
  listeners.forEach((l) => l());
}

const norm = (s: string) => s.trim().toLowerCase().replace(/\s+/g, ' ');
const same = (a: Flag, b: { panel: string; field: string; scope?: string }) =>
  norm(a.panel) === norm(b.panel) && norm(a.field) === norm(b.field) && (a.scope ?? '') === (b.scope ?? '');
const idOf = (f: Flag) => `${norm(f.panel)}\u0000${f.scope ?? ''}\u0000${norm(f.field)}`;

/** Marks just added, whose first field is brought into view once it is on the page. */
let reveal: Flag[] = [];

/** Mark `fields` of `panel`, replacing earlier marks of the same fields; `clear` first takes off
 *  the assistant's other marks on that panel (in that scope). The first is scrolled into view. */
export function addFlags(panel: string, asked: { field: string; note: string }[], scope?: string, clear = false) {
  load();
  // one mark per field: a field named twice (the assistant's note, and one Conduit adds for a
  // secret it left empty) keeps both notes
  const fields: { field: string; note: string }[] = [];
  for (const n of asked) {
    const had = fields.find((m) => norm(m.field) === norm(n.field));
    if (!had) fields.push({ ...n });
    else if (n.note && !had.note.split('; ').includes(n.note)) had.note = had.note ? `${had.note}; ${n.note}` : n.note;
  }
  reveal = fields.map((n) => ({ panel, field: n.field, note: n.note, scope }));
  const kept = flags.filter((f) => !(clear && norm(f.panel) === norm(panel) && (f.scope ?? '') === (scope ?? '')));
  set([...kept.filter((f) => !fields.some((n) => same(f, { panel, field: n.field, scope }))), ...fields.map((n) => ({ panel, field: n.field, note: n.note, scope }))]);
}

function removeFlag(flag: Flag) {
  load();
  set(flags.filter((f) => !same(f, flag)));
}

/** Take off every mark made for one prepared item (its id is their scope). */
export function removeFlagsOf(scope: string) {
  load();
  set(flags.filter((f) => f.scope !== scope));
}

// ---------- panels with request tabs ----------

/** A panel that holds several requests in tabs (HTTP, gRPC): each tab's scope and title, the one
 *  shown, and how to show another. A mark made there belongs to the tab it was made in. */
interface Tabs {
  tabs: { scope: string; title: string }[];
  shown: string;
  show: (scope: string) => void;
}
const tabbed = new Map<string, Tabs>();
const tabListeners = new Set<() => void>();

/** A request tab's scope: the prepared request's id, or the tab's own. */
export const tabScope = (t: { id: number; ai?: { id: string } }) => t.ai?.id ?? `tab-${t.id}`;

/** Tell the marks about a panel's request tabs; the marks of a tab that was closed come off. */
export function useFlagTabs(panel: string, tabs: { scope: string; title: string }[], shown: string, show: (scope: string) => void) {
  const showRef = useRef(show);
  showRef.current = show;
  const key = JSON.stringify([tabs, shown]);
  useEffect(() => {
    tabbed.set(norm(panel), { tabs, shown, show: (s) => showRef.current(s) });
    tabListeners.forEach((l) => l());
    load();
    const open = new Set(tabs.map((t) => t.scope));
    const gone = (f: Flag) => norm(f.panel) === norm(panel) && !!f.scope && !open.has(f.scope);
    if (flags.some(gone)) set(flags.filter((f) => !gone(f)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [panel, key]);
}

function useTabsOf(panel: string): Tabs | undefined {
  return useSyncExternalStore(
    (l) => {
      tabListeners.add(l);
      return () => tabListeners.delete(l);
    },
    () => tabbed.get(norm(panel)),
  );
}

/** Before sending a request: while fields the assistant asked for in its tab are still marked,
 *  the first press says so and the second sends. `allow()` says whether to send now. */
export function useFlagGuard(panel: string, scope: string) {
  const pending = useFlags(panel).filter((f) => f.scope === scope);
  // the tab the first press was in: a press in another tab warns again
  const [armedFor, setArmedFor] = useState<string | null>(null);
  const armed = !!pending.length && armedFor === scope;
  const allow = () => {
    if (!pending.length || armed) {
      setArmedFor(null);
      return true;
    }
    setArmedFor(scope);
    return false;
  };
  return { pending, armed, allow };
}

/** The marks on `panel` (all, when none is named). */
export function useFlags(panel?: string): Flag[] {
  load();
  const all = useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => flags,
  );
  return panel ? all.filter((f) => norm(f.panel) === norm(panel)) : all;
}

// ---------- finding a field on the page ----------

const CONTROLS = 'input:not([type=hidden]):not([type=checkbox]):not([type=radio]), textarea, select';
/** A row of a list of rows (headers, parameters), marked `data-ai-row`: its first control holds
 *  the row's name, the next its value. */
const ROW = '[data-ai-row]';
/** A switch (a checkbox or a radio), named by the words of its label ("AI can read"). */
const SWITCH = 'input[type=checkbox], input[type=radio]';
/** A choice of buttons (Body type, Protocol), named by its aria-label. */
const GROUP = '[role=group][aria-label]';

function panelRoot(panel: string): HTMLElement | null {
  return (
    [...document.querySelectorAll<HTMLElement>('[role=tabpanel]')].find((p) => norm(p.getAttribute('aria-label') ?? '') === norm(panel)) ?? null
  );
}

/** Where a mark is looked for: the panel, or the part of it that shows the mark's tab (null while
 *  another tab is shown). */
function scopeRoot(panel: string, scope?: string): HTMLElement | null {
  const root = panelRoot(panel);
  if (!root || !scope) return root;
  return root.querySelector<HTMLElement>(`[data-ai-scope="${CSS.escape(scope)}"]`);
}

/** A label's own words. For one wrapped round its control ("Timeout [15000] ms"): those before the
 *  control, or after it when none come before; what the control holds never counts. */
function labelText(l: HTMLElement): string {
  const c = l.querySelector(CONTROLS);
  let t = l.textContent ?? '';
  if (c) {
    const r = document.createRange();
    r.selectNodeContents(l);
    r.setEndBefore(c);
    t = r.toString();
    if (!t.trim()) {
      r.selectNodeContents(l);
      r.setStartAfter(c);
      t = r.toString();
    }
  }
  return t.trim().replace(/\s+/g, ' ');
}

/** The value of the `Name: value` line named `field` in a text box; null when it has none. */
function lineValue(t: HTMLTextAreaElement, field: string): string | null {
  const want = norm(field);
  for (const line of t.value.split('\n')) {
    const at = line.indexOf(':');
    if (at > 0 && norm(line.slice(0, at)) === want) return line.slice(at + 1).trim();
  }
  return null;
}

interface Hit {
  control: HTMLElement;
  /** the label that names it */
  label: HTMLElement | null;
  /** named by one `Name: value` line of a text box, not by the box itself */
  line: boolean;
}

/** The control `field` names inside `root`. */
function findField(root: HTMLElement, field: string): Hit | null {
  const want = norm(field);
  for (const label of root.querySelectorAll<HTMLLabelElement>('label')) {
    if (norm(labelText(label)) !== want) continue;
    const control =
      (label.htmlFor ? root.querySelector<HTMLElement>(`#${CSS.escape(label.htmlFor)}`) : null) ?? label.querySelector<HTMLElement>(CONTROLS);
    if (control) return { control, label, line: false };
  }
  for (const c of root.querySelectorAll<HTMLElement>(CONTROLS)) {
    if (c.closest(ROW)) continue;
    if (norm(c.getAttribute('aria-label') ?? '') === want || norm(c.getAttribute('placeholder') ?? '') === want) return { control: c, label: null, line: false };
  }
  // a list of rows: the row whose name is the field, its value (a value never names a row)
  for (const row of root.querySelectorAll<HTMLElement>(ROW)) {
    const [name, value] = row.querySelectorAll<HTMLInputElement>(CONTROLS);
    if (name && value && norm(name.value) === want) return { control: value, label: null, line: false };
  }
  // a header written as text, `Name: value` on a line: the text box that holds it
  for (const t of root.querySelectorAll<HTMLTextAreaElement>('textarea')) {
    if (lineValue(t, field) != null) return { control: t, label: null, line: true };
  }
  // a switch, by its label's words; a choice of buttons, by its name
  for (const label of root.querySelectorAll<HTMLLabelElement>('label')) {
    if (norm(labelText(label)) !== want) continue;
    const control = (label.htmlFor ? root.querySelector<HTMLElement>(`#${CSS.escape(label.htmlFor)}`) : null) ?? label.querySelector<HTMLElement>(SWITCH);
    if (control?.matches(SWITCH)) return { control, label, line: false };
  }
  for (const g of root.querySelectorAll<HTMLElement>(GROUP)) {
    if (norm(g.getAttribute('aria-label') ?? '') === want) return { control: g, label: null, line: false };
  }
  return null;
}

/** What `root` has to fill in, by the names `findField` reads: labels, else names given to the
 *  control itself, and the names of the rows of its lists. */
function fieldsOf(root: HTMLElement): string[] {
  const out = new Set<string>();
  for (const l of root.querySelectorAll<HTMLLabelElement>('label')) {
    const t = labelText(l);
    if (t && (l.htmlFor || l.querySelector(CONTROLS))) out.add(t);
  }
  for (const c of root.querySelectorAll<HTMLElement>(CONTROLS)) {
    if (c.closest(ROW) || c.closest('label')) continue;
    const t = c.getAttribute('aria-label') ?? c.getAttribute('placeholder');
    if (t) out.add(t.trim());
  }
  for (const row of root.querySelectorAll<HTMLElement>(ROW)) {
    const name = row.querySelector<HTMLInputElement>(CONTROLS)?.value.trim();
    if (name) out.add(name);
  }
  for (const l of root.querySelectorAll<HTMLLabelElement>('label')) {
    const t = labelText(l);
    if (t && ((l.htmlFor && root.querySelector(`#${CSS.escape(l.htmlFor)}`)?.matches(SWITCH)) || l.querySelector(SWITCH))) out.add(t);
  }
  for (const g of root.querySelectorAll<HTMLElement>(GROUP)) out.add(g.getAttribute('aria-label')!.trim());
  return [...out].slice(0, 120);
}

// ---------- the marks on the page ----------

interface Placed {
  control: HTMLElement;
  flag: Flag;
  /** a mark on a `Name: value` line: that line's value when it was marked */
  start?: string | null;
}

/** The marks on the page now. */
let placed: Placed[] = [];
/** The marks on each control, read when it is typed in or left. */
const owner = new WeakMap<HTMLElement, Placed[]>();

/** Where each mark is now: its control and label get `data-ai-flag`, the control the notes as its
 *  description; marks no longer wanted come off. */
function apply() {
  const want = new Map<HTMLElement, Placed[]>();
  const labels = new Map<HTMLElement, Flag>();
  const before = new Map(placed.map((p) => [idOf(p.flag), p]));
  for (const f of flags) {
    const root = scopeRoot(f.panel, f.scope);
    const hit = root && findField(root, f.field);
    if (!hit) continue;
    const was = before.get(idOf(f));
    // a line's value as it was when first marked: the mark comes off once that is changed
    const start = hit.line
      ? was?.control === hit.control && was.start !== undefined
        ? was.start
        : lineValue(hit.control as HTMLTextAreaElement, f.field)
      : undefined;
    want.set(hit.control, [...(want.get(hit.control) ?? []), { control: hit.control, flag: f, start }]);
    if (hit.label) labels.set(hit.label, f);
  }
  for (const el of document.querySelectorAll<HTMLElement>('[data-ai-flag]')) {
    if (want.has(el) || labels.has(el)) continue;
    el.removeAttribute('data-ai-flag');
    if (el.hasAttribute('data-ai-described')) {
      if (el.getAttribute('aria-invalid') === 'true') el.removeAttribute('aria-invalid');
      el.removeAttribute('aria-description');
      el.removeAttribute('data-ai-described');
      el.style.removeProperty('--ai-room');
      owner.delete(el);
    }
  }
  for (const [el, ps] of want) {
    const names = ps.map((p) => p.flag.field).join(', ');
    if (el.getAttribute('data-ai-flag') !== names) el.setAttribute('data-ai-flag', names);
    if (!el.hasAttribute('aria-invalid')) el.setAttribute('aria-invalid', 'true');
    // read out with the field by screen readers; drawn inside it by the keeper below
    const said = `The AI assistant asks you to fill this: ${ps.map((p) => p.flag.note).join('; ')}`;
    if (el.getAttribute('aria-description') !== said) el.setAttribute('aria-description', said);
    if (!el.hasAttribute('data-ai-described')) el.setAttribute('data-ai-described', '');
    owner.set(el, ps);
  }
  for (const [el, f] of labels) if (el.getAttribute('data-ai-flag') !== f.field) el.setAttribute('data-ai-flag', f.field);
  placed = [...want.values()].flat();
  // the first of the marks just added, brought into view: the user sees what to fill. In a panel
  // not shown yet (the assistant prepared it elsewhere) it waits until the user opens that panel.
  const first = reveal.length ? placed.find((p) => reveal.some((r) => same(r, p.flag))) : undefined;
  if (first && first.control.getClientRects().length > 0) {
    reveal = [];
    first.control.scrollIntoView({ block: 'center', behavior: 'smooth' });
  }
}

/** The part of a control on screen, cut by what scrolls it: null when none of it shows (a hidden
 *  panel, scrolled out of its list). */
function shownRect(el: HTMLElement): DOMRect | null {
  const r = el.getBoundingClientRect();
  if (!r.width || !r.height) return null;
  let [top, bottom, left, right] = [r.top, r.bottom, r.left, r.right];
  for (let p = el.parentElement; p; p = p.parentElement) {
    const o = getComputedStyle(p);
    if (/(auto|scroll|hidden)/.test(o.overflow + o.overflowX + o.overflowY)) {
      const c = p.getBoundingClientRect();
      [top, bottom, left, right] = [Math.max(top, c.top), Math.min(bottom, c.bottom), Math.max(left, c.left), Math.min(right, c.right)];
    }
  }
  [top, bottom, left, right] = [Math.max(top, 0), Math.min(bottom, window.innerHeight), Math.max(left, 0), Math.min(right, window.innerWidth)];
  return bottom - top > 4 && right - left > 4 ? new DOMRect(left, top, right - left, bottom - top) : null;
}

const PILL_H = 20;
/** Below this width a control's notes show as just their tag, on its corner (the note is in the
 *  list above). */
const NARROW = 200;

interface Pill {
  id: string;
  flag: Flag;
  control: HTMLElement;
  /** the control's box, and the part of it on screen */
  box: DOMRect;
  shown: DOMRect;
  /** room left at the control's right end: a select's arrow */
  inset: number;
  /** its place among the control's notes */
  nth: number;
  count: number;
}

/** A note for each mark on screen, with where its control is. */
function pills(): Pill[] {
  const out: Pill[] = [];
  const byControl = new Map<HTMLElement, Placed[]>();
  for (const p of placed) byControl.set(p.control, [...(byControl.get(p.control) ?? []), p]);
  for (const [control, ps] of byControl) {
    const shown = shownRect(control);
    if (!shown) continue;
    const box = control.getBoundingClientRect();
    const inset = control.tagName === 'SELECT' ? 26 : 5;
    ps.forEach((p, nth) => out.push({ id: idOf(p.flag), flag: p.flag, control, box, shown, inset, nth, count: ps.length }));
  }
  return out;
}

const pillsKey = (ps: Pill[]) =>
  ps
    .map((p) => `${p.id}|${p.flag.note}|${[p.box.x, p.box.y, p.box.width, p.box.height, p.shown.x, p.shown.y, p.shown.width, p.shown.height].map(Math.round).join(',')}`)
    .join('\n');

/** Whether the page shows the control at (x, y), not a menu, a dialog or a sticky bar over it. */
function onTop(control: HTMLElement, x: number, y: number): boolean {
  const top = document.elementsFromPoint(x, y).find((e) => !e.closest('.ai-pills'));
  return !!top && (top === control || control.contains(top));
}

/** Put the notes where they go, inside their control's right end: across a one-line control (side
 *  by side when it has several), from the top of a taller one (stacked), on the corner of a narrow
 *  one. Room is kept for them in the control so its text never runs under them, and a note is
 *  hidden wherever something else is drawn over its control. */
function arrange(layer: HTMLElement | null, notes: Pill[]) {
  if (!layer) return;
  const els = new Map([...layer.querySelectorAll<HTMLElement>('.ai-pill')].map((e) => [e.dataset.id ?? '', e]));
  const used = new Map<HTMLElement, number>();
  const room = new Map<HTMLElement, number>();
  for (const p of notes) {
    const el = els.get(p.id);
    if (!el) continue;
    const compact = p.box.width < NARROW;
    el.classList.toggle('ai-pill-compact', compact);
    if (compact) {
      // a short tag inside the control's right end, with room kept for it: nothing of the field,
      // its border or its value is covered
      el.style.maxWidth = '';
      const w = el.offsetWidth;
      const right = p.box.right - p.inset - (used.get(p.control) ?? 0);
      const top = p.box.top + (Math.min(p.box.height, 2 * PILL_H) - PILL_H) / 2;
      used.set(p.control, (used.get(p.control) ?? 0) + w + 4);
      room.set(p.control, used.get(p.control) ?? 0);
      el.style.left = `${right - w}px`;
      el.style.top = `${top}px`;
      const seen = top >= p.shown.top - 0.5 && top + PILL_H <= p.shown.bottom + 0.5 && right <= p.shown.right + 0.5 && onTop(p.control, right - w / 2, top + PILL_H / 2);
      el.style.visibility = seen ? '' : 'hidden';
      continue;
    }
    const tall = p.box.height >= 2 * PILL_H + 8;
    el.style.maxWidth = `${Math.max(48, (p.box.width - p.inset - 24) * (tall ? 0.6 : 0.55 / p.count))}px`;
    const w = el.offsetWidth;
    const right = p.box.right - p.inset - (tall ? 0 : (used.get(p.control) ?? 0));
    const top = tall ? Math.max(p.box.top + 5, p.shown.top + 4) + p.nth * (PILL_H + 4) : p.box.top + (p.box.height - PILL_H) / 2;
    used.set(p.control, (used.get(p.control) ?? 0) + w + 4);
    room.set(p.control, tall ? Math.max(room.get(p.control) ?? 0, w + 4) : (used.get(p.control) ?? 0));
    el.style.left = `${right - w}px`;
    el.style.top = `${top}px`;
    const fits = top >= p.shown.top - 0.5 && top + PILL_H <= p.shown.bottom + 0.5 && right - w >= p.shown.left - 0.5 && right <= p.shown.right + 0.5;
    const seen = fits && [right - w + 3, right - w / 2, right - 3].every((x) => onTop(p.control, x, top + PILL_H / 2));
    el.style.visibility = seen ? '' : 'hidden';
  }
  for (const [control, px] of room) {
    const v = `${Math.ceil(px)}px`;
    if (control.style.getPropertyValue('--ai-room') !== v) control.style.setProperty('--ai-room', v);
  }
}

/** Keep the marks on the page, wherever the panels redraw, and take one off when its field is
 *  filled in. Mounted once. */
export function AiFlagKeeper() {
  const all = useFlags();
  const [notes, setNotes] = useState<Pill[]>([]);
  const layer = useRef<HTMLDivElement>(null);
  const drawn = useRef<Pill[]>([]);
  drawn.current = notes;
  useLayoutEffect(() => arrange(layer.current, notes), [notes]);
  useEffect(() => {
    // nothing marked: the page is not watched
    if (!all.length) {
      apply();
      setNotes([]);
      return;
    }
    let key: string | null = null;
    const place = () => {
      apply();
      const next = pills();
      const k = pillsKey(next);
      if (k !== key) {
        key = k;
        setNotes(next);
      } else arrange(layer.current, drawn.current);
    };
    place();
    let frame = 0;
    const later = () => {
      if (!frame) frame = requestAnimationFrame(() => ((frame = 0), place()));
    };
    // the notes' own redraws are not the page changing
    const watch = new MutationObserver((records) => {
      if (records.some((r) => !(r.target as HTMLElement).closest?.('.ai-pills'))) later();
    });
    watch.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['hidden', 'class', 'style', 'open'] });
    // A control's mark comes off when it is typed in. A mark on a `Name: value` line comes off
    // once the box is left with that line's value changed (or the line gone): typing elsewhere in
    // the box does not count.
    // Taken off on the next tick: this listener runs (capturing) before React's onChange, and a
    // mark removed now re-renders the page first, resetting the controlled field to its old value
    // and dropping what was just typed (or the whole value Playwright's fill() set).
    const typed = (e: Event) => {
      const marks = (owner.get(e.target as HTMLElement) ?? []).filter((p) => p.start === undefined);
      if (marks.length) setTimeout(() => marks.forEach((p) => removeFlag(p.flag)));
    };
    // a choice of buttons is answered by a click on one of them
    const picked = (e: Event) => {
      const g = (e.target as HTMLElement).closest?.(GROUP) as HTMLElement | null;
      const marks = g ? (owner.get(g) ?? []) : [];
      if (marks.length) setTimeout(() => marks.forEach((p) => removeFlag(p.flag)));
    };
    const left = (e: Event) => {
      const el = e.target as HTMLTextAreaElement;
      for (const p of owner.get(el) ?? []) if (p.start !== undefined && lineValue(el, p.flag.field) !== p.start) removeFlag(p.flag);
    };
    document.addEventListener('input', typed, true);
    document.addEventListener('change', typed, true);
    document.addEventListener('click', picked, true);
    document.addEventListener('focusout', left, true);
    window.addEventListener('scroll', later, true);
    window.addEventListener('resize', later);
    return () => {
      watch.disconnect();
      cancelAnimationFrame(frame);
      document.removeEventListener('input', typed, true);
      document.removeEventListener('change', typed, true);
      document.removeEventListener('click', picked, true);
      document.removeEventListener('focusout', left, true);
      window.removeEventListener('scroll', later, true);
      window.removeEventListener('resize', later);
    };
  }, [all]);
  if (!notes.length) return null;
  return createPortal(
    <div className="ai-pills" ref={layer}>
      {notes.map((p) => (
        <div key={p.id} data-id={p.id} className="ai-pill" title={`${p.flag.field}: ${p.flag.note}`}>
          <button type="button" className="ai-pill-note" onClick={() => p.control.focus()} aria-hidden tabIndex={-1}>
            <span className="ai-pill-tag">AI</span>
            <span className="ai-pill-text">{p.flag.note}</span>
          </button>
          <button type="button" className="ai-pill-x" aria-label={`Take the mark off ${p.flag.field}`} title="Take the mark off" onClick={() => removeFlag(p.flag)}>
            ×
          </button>
        </div>
      ))}
    </div>,
    document.body,
  );
}

const frames = (n: number): Promise<void> => new Promise((done) => (n ? requestAnimationFrame(() => void frames(n - 1).then(done)) : done()));

/** Mark fields as the assistant asked, once the panel is in view, and say which were found. In a
 *  panel with request tabs the marks belong to the tab shown. */
export async function flagFromAssistant(
  panel: string | null,
  fields: { field: string; note: string }[],
  clear: boolean,
): Promise<{ found: string[]; missing: string[]; available?: string[]; error?: string }> {
  const panels = () => [...document.querySelectorAll('[role=tabpanel]')].map((p) => p.getAttribute('aria-label')).filter(Boolean) as string[];
  if (!panel) return { found: [], missing: fields.map((f) => f.field), error: 'there is no such panel', available: panels() };
  // after the panel has come forward and drawn
  await frames(2);
  const whole = panelRoot(panel);
  if (!whole) return { found: [], missing: fields.map((f) => f.field), available: panels() };
  const scope = tabbed.get(norm(panel))?.shown;
  addFlags(panel, fields, scope, clear);
  const root = scopeRoot(panel, scope) ?? whole;
  const found = fields.filter((f) => findField(root, f.field)).map((f) => f.field);
  const missing = fields.map((f) => f.field).filter((f) => !found.includes(f));
  // a mark that names nothing on the page is not kept: it would list a field the user cannot
  // find; the assistant is told, with the fields the panel has
  for (const field of missing) removeFlag({ panel, field, note: '', scope });
  return missing.length ? { found, missing, available: fieldsOf(root) } : { found, missing };
}

/** The marks on a panel, listed at its top: each with its note (and its tab, when another is
 *  shown), a way to the field, and a way to take it off. */
export function AiFlagList({ panel }: { panel: string }) {
  const list = useFlags(panel);
  const tabs = useTabsOf(panel);
  if (!list.length) return null;
  const tabOf = (f: Flag) => (f.scope && tabs && f.scope !== tabs.shown ? (tabs.tabs.find((t) => t.scope === f.scope)?.title ?? null) : null);
  const go = async (f: Flag) => {
    if (f.scope && tabs && f.scope !== tabs.shown) {
      tabs.show(f.scope);
      await frames(2);
    }
    const root = scopeRoot(f.panel, f.scope);
    const hit = root && findField(root, f.field);
    if (hit) unfoldFor(hit.control);
    hit?.control.scrollIntoView({ block: 'center' });
    hit?.control.focus();
  };
  return (
    <div className="ai-flags" role="region" aria-label="Fields the AI assistant asks you to fill">
      <b>The AI assistant asks you to fill:</b>
      <ul>
        {list.map((f) => {
          const tab = tabOf(f);
          return (
            <li key={idOf(f)}>
              <button type="button" className="btn-ghost btn-sm ai-flags-field" onClick={() => void go(f)} title={tab ? `Go to the field, in the tab ${tab}` : 'Go to the field'}>
                {f.field}
              </button>
              <span className="ai-flags-note" title={f.note}>
                {tab && <span className="badge ai-flags-tab">in {tab}</span>}
                {f.note}
              </span>
              <button type="button" className="chip-x" aria-label={`Done with ${f.field}`} title="Take the mark off" onClick={() => removeFlag(f)}>
                ×
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
