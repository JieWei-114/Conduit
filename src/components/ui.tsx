import { CopyButton } from './AttemptLog';
import { formatJson } from '../lib/json';
import { useStoreFailure } from '../lib/storeStatus';
import { confirmLabel, useArmedConfirm } from '../hooks/useArmedConfirm';
import {
  Component,
  Fragment,
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ClipboardEvent,
  type ErrorInfo,
  type KeyboardEvent,
  type ReactNode,
  type TextareaHTMLAttributes,
} from 'react';
import { HereIcon } from './Icon';
import { LongValue } from './LongValue';

/** For a list of pages that becomes a sideways row on a narrow window: the picked one is brought
 *  into view, when it changes and when the row appears. */
export function useActiveInView(picked: string) {
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const row = list.current;
    if (!row) return;
    const show = () => {
      const on = row.querySelector<HTMLElement>('.navitem.active');
      if (on && row.scrollWidth > row.clientWidth) row.scrollLeft = on.offsetLeft - row.offsetLeft - (row.clientWidth - on.offsetWidth) / 2;
    };
    show();
    const seen = new ResizeObserver(show);
    seen.observe(row);
    return () => seen.disconnect();
  }, [picked]);
  return list;
}

export function PanelHead({
  title,
  tagline,
  badge,
  actions,
}: {
  title: ReactNode;
  tagline?: ReactNode;
  badge?: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <div className="panel-head">
      <div className="panel-head-text">
        <h2 className="panel-title">
          <HereIcon />
          {title}
          {badge && <span className="badge">{badge}</span>}
        </h2>
        {tagline && <div className="panel-tagline">{tagline}</div>}
      </div>
      {actions && <div className="panel-head-actions">{actions}</div>}
    </div>
  );
}

export function Section({
  title,
  hint,
  actions,
  flush,
  children,
  className,
}: {
  title?: ReactNode;
  hint?: ReactNode;
  actions?: ReactNode;
  flush?: boolean;
  children?: ReactNode;
  className?: string;
}) {
  return (
    <section className={`section ${flush ? 'section-flush' : ''} ${className ?? ''}`}>
      {(title || actions) && (
        <div className="section-head">
          {title && <h3 className="section-title">{title}</h3>}
          {actions && <div className="spacer inline">{actions}</div>}
        </div>
      )}
      {hint && <div className="hint">{hint}</div>}
      {children}
    </section>
  );
}

export function Empty({
  title,
  hint,
  children,
  compact,
  className,
}: {
  title: ReactNode;
  hint?: ReactNode;
  children?: ReactNode;
  compact?: boolean;
  className?: string;
}) {
  return (
    <div className={`empty ${compact ? 'compact' : ''} ${className ?? ''}`}>
      {!compact && <HereIcon large />}
      <div className="empty-title">{title}</div>
      {hint && <div className="empty-hint">{hint}</div>}
      {children && <div className="empty-actions">{children}</div>}
    </div>
  );
}

type TabState = 'live' | 'connecting' | 'error' | 'busy' | undefined;

function tabTitle(label: string, title?: string): string {
  const t = title?.trim();
  return !t || t === label ? label : `${label}\n${t}`;
}

export function ReqTabs<T extends { id: number }>({
  tabs,
  activeId,
  ariaLabel,
  label,
  title,
  state,
  onSelect,
  onClose,
  onAdd,
  addTitle = 'New tab',
  unsent,
}: {
  tabs: T[];
  activeId: number;
  ariaLabel: string;
  label: (t: T) => string;
  title?: (t: T) => string;
  state?: (t: T) => TabState;
  onSelect: (id: number) => void;
  onClose: (id: number) => void;
  onAdd: () => void;
  addTitle?: string;
  /** a tab holding changes that were neither sent nor saved: closing it asks for a second click */
  unsent?: (t: T) => boolean;
}) {
  // the tab shown is scrolled into the strip: a new one opens past the edge on a phone
  const strip = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = strip.current?.querySelector<HTMLElement>('.req-tab.active');
    el?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }, [activeId, tabs.length]);
  const closing = useArmedConfirm();
  const close = (t: T) => {
    if (unsent?.(t) && !closing.isArmed(String(t.id))) return closing.arm(String(t.id));
    closing.disarm();
    onClose(t.id);
  };
  return (
    <div className="req-tabs" role="tablist" aria-label={ariaLabel} ref={strip}>
      {tabs.map((t) => {
        const s = state?.(t);
        return (
          <div key={t.id} className={`req-tab ${t.id === activeId ? 'active' : ''}`} role="presentation" title={tabTitle(label(t), title?.(t))}>
            <button type="button" className="req-tab-main" role="tab" aria-selected={t.id === activeId} onClick={() => onSelect(t.id)}>
              {s && <span className={`dot ${s === 'busy' ? 'connecting' : s}`} aria-label={s} />}
              <span className="req-tab-label">{label(t)}</span>
            </button>
            {/* beside the tab, not inside it: a control nested in a tab is not announced or reached as one */}
            {tabs.length > 1 && (
              <button
                type="button"
                className={`chip-x ${closing.showsArmed(String(t.id)) ? 'chip-x-armed' : ''}`}
                aria-label={closing.showsArmed(String(t.id)) ? `${confirmLabel('close')} ${label(t)}` : `Close ${label(t)}`}
                title={closing.showsArmed(String(t.id)) ? `${confirmLabel('close it')}: its changes were not sent or saved` : 'Close tab'}
                onClick={() => close(t)}
                onMouseLeave={closing.disarm}
                onBlur={closing.disarm}
              >
                {closing.showsArmed(String(t.id)) ? 'Close?' : '✕'}
              </button>
            )}
          </div>
        );
      })}
      <button type="button" className="req-tab req-tab-add" aria-label={addTitle} title={addTitle} onClick={onAdd}>
        +
      </button>
    </div>
  );
}

const LONG_MAX_LINES = 6;

function fitHeight(el: HTMLTextAreaElement) {
  const cs = getComputedStyle(el);
  const line = parseFloat(cs.lineHeight) || 18;
  const chrome =
    parseFloat(cs.paddingTop) + parseFloat(cs.paddingBottom) + parseFloat(cs.borderTopWidth) + parseFloat(cs.borderBottomWidth);
  el.style.height = '0px';
  const full = el.scrollHeight + parseFloat(cs.borderTopWidth) + parseFloat(cs.borderBottomWidth);
  const max = line * LONG_MAX_LINES + chrome;
  el.style.height = `${Math.ceil(Math.min(full, max))}px`;
  el.style.overflowY = full > max + 1 ? 'auto' : 'hidden';
}

export function LongField({
  value,
  onChange,
  onEnter,
  onKeyDown,
  onBlur,
  url = false,
  suggestions,
  className,
  ...rest
}: Omit<TextareaHTMLAttributes<HTMLTextAreaElement>, 'value' | 'onChange' | 'rows'> & {
  value: string;
  onChange?: (next: string) => void;
  onEnter?: (e: KeyboardEvent<HTMLTextAreaElement>) => void;
  url?: boolean;
  suggestions?: string[];
}) {
  const ref = useRef<HTMLTextAreaElement>(null);
  const [open, setOpen] = useState(false);
  const [hi, setHi] = useState(-1);
  const clean = (s: string) => (url ? s.replace(/\s*[\r\n]+\s*/g, '') : s.replace(/\r\n?|\n/g, ' '));
  const q = value.trim().toLowerCase();
  const matches =
    open && suggestions
      ? suggestions.filter((o) => o !== value && o.toLowerCase().includes(q)).slice(0, 50)
      : [];

  useLayoutEffect(() => {
    if (ref.current) fitHeight(ref.current);
  }, [value]);

  useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    let width = el.clientWidth;
    let frame = 0;
    const ro = new ResizeObserver(() => {
      if (el.clientWidth === width) return;
      width = el.clientWidth;
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => fitHeight(el));
    });
    ro.observe(el);
    return () => {
      cancelAnimationFrame(frame);
      ro.disconnect();
    };
  }, []);

  const pick = (o: string) => {
    onChange?.(o);
    setOpen(false);
    setHi(-1);
  };

  const keyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    onKeyDown?.(e);
    if (suggestions) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        if (!open) return setOpen(true);
        const n = matches.length;
        if (n) setHi((h) => (e.key === 'ArrowDown' ? (h + 1) % n : (h - 1 + n) % n));
        return;
      }
      if (e.key === 'Escape' && open) {
        e.preventDefault();
        setOpen(false);
        return;
      }
      if (e.key === 'Enter' && matches[hi] !== undefined) {
        e.preventDefault();
        pick(matches[hi]);
        return;
      }
    }
    if (e.key !== 'Enter' || e.nativeEvent.isComposing) return;
    e.preventDefault();
    onEnter?.(e);
  };

  const paste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const text = e.clipboardData.getData('text/plain');
    if (!/[\r\n]/.test(text)) return;
    e.preventDefault();
    const cleaned = clean(text.replace(/^\s+|\s+$/g, ''));
    if (!document.execCommand('insertText', false, cleaned)) {
      const el = e.currentTarget;
      const next = el.value.slice(0, el.selectionStart) + cleaned + el.value.slice(el.selectionEnd);
      onChange?.(next);
    }
  };

  const field = (
    <textarea
      ref={ref}
      rows={1}
      className={`long ${suggestions ? '' : className ?? ''}`}
      value={value}
      onChange={(e) => {
        onChange?.(clean(e.target.value));
        if (suggestions) {
          setOpen(true);
          setHi(-1);
        }
      }}
      onKeyDown={keyDown}
      onPaste={paste}
      onBlur={(e) => {
        setOpen(false);
        onBlur?.(e);
      }}
      role={suggestions ? 'combobox' : undefined}
      aria-expanded={suggestions ? matches.length > 0 : undefined}
      aria-autocomplete={suggestions ? 'list' : undefined}
      {...rest}
    />
  );
  if (!suggestions) return field;
  return (
    <div className={`long-combo ${className ?? ''}`}>
      {field}
      {matches.length > 0 && (
        <ul className="long-options" role="listbox">
          {matches.map((o, i) => (
            <li
              key={o}
              role="option"
              aria-selected={i === hi}
              className={i === hi ? 'on' : undefined}
              onMouseDown={(e) => {
                e.preventDefault();
                pick(o);
              }}
            >
              {o}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function ConnPill({ state, text }: { state: 'idle' | 'connecting' | 'live' | 'error'; text: string }) {
  const cls = state === 'live' ? 'ok live' : state === 'error' ? 'bad' : state === 'connecting' ? 'warn live' : '';
  return (
    <span className={`pill ${cls}`} aria-live="polite" title={text}>
      {text}
    </span>
  );
}

export function useStableCallback<A extends unknown[], R>(fn: (...args: A) => R): (...args: A) => R {
  const ref = useRef(fn);
  useLayoutEffect(() => {
    ref.current = fn;
  });
  return useCallback((...args: A) => ref.current(...args), []);
}

const pending = new Map<string, { timer: ReturnType<typeof setTimeout>; value: () => string }>();
const discardHooks = new Set<() => void | Promise<void>>();
let discarded = false;

export function flushPending() {
  if (discarded) return;
  for (const [key, p] of pending) {
    clearTimeout(p.timer);
    localStorage.setItem(key, p.value());
  }
  pending.clear();
}

export function isDiscarded() {
  return discarded;
}

export function onDiscard(fn: () => void | Promise<void>) {
  discardHooks.add(fn);
}

export function discardPending() {
  discarded = true;
  for (const p of pending.values()) clearTimeout(p.timer);
  pending.clear();
  return Promise.all([...discardHooks].map((fn) => fn())).then(() => undefined);
}

export function persistLater(key: string, value: () => string, delay = 300) {
  if (discarded) return;
  const prev = pending.get(key);
  if (prev) clearTimeout(prev.timer);
  const timer = setTimeout(() => {
    pending.delete(key);
    localStorage.setItem(key, value());
  }, delay);
  pending.set(key, { timer, value });
}

export function usePersist(key: string, value: unknown, serialize: () => string, delay = 300) {
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    persistLater(key, serialize, delay);
  }, [value]);
}

/** Whether this is a Mac, read from the user agent (`navigator.platform` is deprecated). */
const IS_MAC = typeof navigator !== 'undefined' && /Mac/i.test((navigator as { userAgentData?: { platform?: string } }).userAgentData?.platform || navigator.userAgent);
/** The modifier key as this OS spells it, for shortcut hints. */
export const MOD = IS_MAC ? '⌘' : 'Ctrl';
/** The key that sends from a multi-line field, as this OS spells it. */
export const SEND_KEY = IS_MAC ? '⌘↵' : 'Ctrl↵';

export function tryJson(s: unknown): string | null {
  if (typeof s !== 'string') return null;
  const t = s.trim();
  if (!(t.startsWith('{') || t.startsWith('['))) return null;
  try {
    return formatJson(t, 2);
  } catch {
    return null;
  }
}

function timeOf(at?: string): string {
  if (!at) return '';
  const d = new Date(at);
  return Number.isNaN(d.getTime()) ? at : d.toLocaleTimeString();
}

export const FeedRow = memo(function FeedRow({
  channel,
  at,
  text,
  meta,
  tone,
  copy,
  pretty = true,
  clip = false,
}: {
  channel: ReactNode;
  at?: string;
  text: string;
  meta?: string;
  tone?: string;
  copy?: boolean;
  pretty?: boolean;
  /** show a long message's start and "Show all" (a dialog with the whole value), not all of it */
  clip?: boolean;
}) {
  const shown = pretty ? tryJson(text) ?? text : text;
  return (
    <div className={`feed-item ${tone ?? ''}`}>
      <div className="feed-top">
        <span className="feed-ch">{channel}</span>
        <span className="feed-time">{timeOf(at)}</span>
        {copy && text && <CopyButton text={text} title="Copy this message" />}
      </div>
      {meta && <div className="feed-props">{meta}</div>}
      {text && (clip ? <LongValue text={text} pretty={pretty} title="Message value" className="feed-msg" /> : <div className="feed-msg">{shown}</div>)}
    </div>
  );
});

/** Whether the AI assistant may read through a saved connection on its own: run read-only
 *  queries or commands, or wait for messages. Off unless the user turns it on. */
export function AiReadToggle({
  name,
  checked,
  onChange,
  label = 'AI can read',
  disabled = false,
  hint,
  offHint,
}: {
  name: string;
  checked: boolean;
  onChange: (on: boolean) => void;
  label?: string;
  disabled?: boolean;
  /** what the box means here; the default speaks of reading through a connection */
  hint?: ReactNode;
  /** what is left to the assistant while it is off, where it can still prepare things here */
  offHint?: string;
}) {
  const hintId = useId();
  // the server decides from the saved file, so a change that is not saved does not reach it
  const { failure } = useStoreFailure();
  return (
    <div className="ai-read">
      <label className="check" title={`Let the AI assistant use "${name}" without asking each time`}>
        <input
          type="checkbox"
          checked={checked}
          disabled={disabled}
          aria-describedby={hintId}
          onChange={(e) => {
            onChange(e.target.checked);
            // saved at once rather than after the usual pause: the assistant goes by the file
            void (window as unknown as { __conduitFlush?: () => Promise<void> }).__conduitFlush?.();
          }}
        />
        {label}
      </label>
      <span id={hintId} className="hint m-0">
        {hint ??
          (checked
            ? `The assistant may read through "${name}" on its own; what it reads goes to its provider. Writes still need you.`
            : (offHint ?? 'The assistant cannot read here on its own.'))}
      </span>
      {failure && (
        <span className="error m-0">
          Saving is off this launch, so this change does not reach Conduit's server: the assistant still goes by
          what was saved before.
        </span>
      )}
    </div>
  );
}

/** The right side of a panel with nothing open, when sources or connections are saved: each a
 *  click away, rather than a hint to set one up. */
export function SavedStart({ title, what, items, action, onOpen }: { title: string; what: string; items: { name: string; hint?: string }[]; action: string; onOpen: (name: string) => void }) {
  return (
    <div className="empty saved-start">
      <HereIcon large />
      <div className="empty-title">{title}</div>
      <div className="empty-hint">
        Your saved {what}: {action.toLowerCase()} one, or set up another on the left.
      </div>
      <ul className="saved-start-list">
        {items.map((it) => (
          <li key={it.name}>
            <button type="button" className="btn-secondary btn-sm" title={`${action} ${it.name}`} onClick={() => onOpen(it.name)}>
              {action} <b>{it.name}</b>
            </button>
            {it.hint && <span className="faint mono">{it.hint}</span>}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** One panel's content kept apart from the rest: a panel that throws while it renders shows what
 *  went wrong and a way back, instead of React unmounting the whole window. The other panels, their
 *  tabs and what they hold stay as they are. */
/** What failed to draw, caught so the rest keeps working: a whole panel, or one tool inside a
 *  panel (a Utils tool), which leaves the panel and its other tools in place. */
export class PanelBoundary extends Component<{ name: string; tool?: boolean; children: ReactNode }, { error: Error | null; tries: number }> {
  state = { error: null as Error | null, tries: 0 };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`The ${this.props.name} ${this.props.tool ? 'tool' : 'panel'} stopped:`, error, info.componentStack);
  }

  render() {
    const { error, tries } = this.state;
    // a new key on retry mounts the panel afresh, its state from storage
    if (!error) return <Fragment key={tries}>{this.props.children}</Fragment>;
    const text = `${error.name}: ${error.message}\n${error.stack ?? ''}`.trim();
    return (
      <div className="panel-boundary" role="alert">
        <Empty
          title={`The ${this.props.name} ${this.props.tool ? 'tool' : 'panel'} hit a problem`}
          hint={
            this.props.tool ? (
              <>Something it was showing could not be drawn. The other tools are not affected. Try again to reopen it.</>
            ) : (
              <>
                Something it was showing could not be drawn. The other panels are not affected. Try again to reopen this
                panel; what it had saved is kept.
              </>
            )
          }
        >
          <button className="btn-primary btn-sm" onClick={() => this.setState((s) => ({ error: null, tries: s.tries + 1 }))}>
            Try again
          </button>
          <CopyButton text={text} label="Copy details" title="Copy the error and where it happened, to report it" />
        </Empty>
        <pre className="boundary-detail">{error.message}</pre>
      </div>
    );
  }
}
