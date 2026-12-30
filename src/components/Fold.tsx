import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { flushSync } from 'react-dom';
import { onUnfold, useFold } from '../lib/folds';
import { openDialog } from '../lib/shortcuts';
import { Here, HereIcon } from './Icon';

type Drawn = 'side' | 'left' | 'right' | 'close';
const PATHS: Record<Drawn, ReactNode> = {
  side: <><rect x="3.5" y="5" width="17" height="14" rx="2.5" /><path d="M9.5 5v14" /></>,
  left: <path d="m14.5 6-6 6 6 6" />,
  right: <path d="m9.5 6 6 6-6 6" />,
  close: <path d="m6.5 6.5 11 11M17.5 6.5l-11 11" />,
};

/** A small button with a drawing only: what it does is its title and its name. */
export function MarkButton({ mark, label, className = '', pressed, onClick }: { mark: Drawn; label: string; className?: string; pressed?: boolean; onClick: () => void }) {
  return (
    <button type="button" className={`btn-ghost btn-icon mark-btn ${className}`} title={label} aria-label={label} aria-pressed={pressed} onClick={onClick}>
      <svg className="icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
        {PATHS[mark]}
      </svg>
    </button>
  );
}

/** The top of a panel's own list: whose it is, and a button that leaves only its icons. */
export function NavTop({ title, fold }: { title: string; fold: string }) {
  const [folded, setFolded] = useFold(fold);
  return (
    <div className="navlist-title">
      <span className="nav-whose" aria-hidden>
        <HereIcon />
        {title}
      </span>
      <MarkButton mark="side" className="nav-fold" label={folded ? 'Show the names' : 'Show only the icons'} onClick={() => setFolded(folded ? '' : 'icons')} />
    </div>
  );
}

/** A panel in two halves, the form and its results. Either can be folded away for the other to
 *  take the whole width; the one folded stays as a strip that brings it back. Side by side only:
 *  a narrow window has them one under the other. */
export function Halves({ children, ...rest }: { children: ReactNode; 'data-ai-scope'?: string }) {
  const panel = useContext(Here)?.icon ?? 'panel';
  const [away, setAway] = useFold(`${panel}.halves`);
  const [news, setNews] = useState(false);
  const root = useRef<HTMLDivElement>(null);

  // something sent to a folded half (the assistant's request, a field to fill in) opens it
  useEffect(
    () =>
      onUnfold(root.current!, (at) => {
        const side = at.closest('.left') ? 'left' : at.closest('.right') ? 'right' : '';
        // at once: what asked goes on to focus the field, which must be on screen by then
        if (!side || side === away) flushSync(() => setAway(''));
      }),
    [away],
  );

  // what arrives in a folded half is said on its strip
  useEffect(() => {
    setNews(false);
    const half = away && root.current?.querySelector(`:scope > .${away}`);
    if (!half) return;
    const seen = new MutationObserver(() => setNews(true));
    seen.observe(half, { childList: true, characterData: true, subtree: true });
    return () => seen.disconnect();
  }, [away]);

  // the button pressed is gone: the keyboard goes on from the one in its place
  const fold = (to: string) => {
    flushSync(() => setAway(to));
    root.current?.querySelector<HTMLElement>(':scope > .halves-edge button')?.focus();
  };

  const name = away === 'left' ? 'Form' : 'Results';
  return (
    <div className={`layout ${away ? `${away}-away` : ''}`} ref={root} {...rest}>
      {children}
      <div className="halves-edge">
        {away ? (
          <button type="button" className="halves-strip" aria-label={`Show the ${name.toLowerCase()}`} title={`Show the ${name.toLowerCase()}${news ? ': something changed there' : ''}`} onClick={() => fold('')}>
            <span>{name}</span>
            {news && <i className="halves-news" />}
          </button>
        ) : (
          <div className="halves-grip">
            <MarkButton mark="left" label="Hide the form, on the left" onClick={() => fold('left')} />
            <MarkButton mark="right" label="Hide the results, on the right" onClick={() => fold('right')} />
          </div>
        )}
      </div>
    </div>
  );
}

const typing = (el: Element | null) => !!el?.closest('input:not([type="checkbox"], [type="radio"]), textarea, [contenteditable="true"]');

/** Closes what is open in the `Split` around it, or says what is typed there and not added yet. */
const Closing = createContext<{ close: () => void; unsent: string }>({ close: () => undefined, unsent: '' });

/** A list beside what is open from it. Nothing open: the list has the whole width. Esc closes what
 *  is open, and the list can be folded away while one reads. */
export function Split({ open, onClose, className = '', list, children }: { open: boolean; onClose: () => void; className?: string; list: ReactNode; children: ReactNode }) {
  const [listFold] = useFold('ai.list');
  const root = useRef<HTMLDivElement>(null);
  const [unsent, setUnsent] = useState('');
  const close = () => {
    // a step, a link or a sub-task typed and not added goes with what is closed: said once first
    const field = [...(root.current?.querySelectorAll<HTMLInputElement>('.split-detail [data-unsent] input') ?? [])].find((i) => i.value.trim());
    if (field && !unsent) {
      setUnsent(field.value.trim());
      return field.focus();
    }
    // the keyboard goes on from the row it was opened from
    const row = root.current?.querySelector<HTMLElement>('.split-list [aria-current="true"]');
    onClose();
    requestAnimationFrame(() => (document.activeElement === document.body || !document.activeElement) && row?.isConnected && row.focus({ preventScroll: true }));
  };
  const latest = useRef(close);
  latest.current = close;
  useEffect(() => {
    if (!open) return setUnsent('');
    const onKey = (e: KeyboardEvent) => {
      // Esc in a text field, a menu or a dialog is theirs; a panel not shown does not answer
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing || typing(e.target as Element) || openDialog() !== 'none' || !root.current?.offsetParent) return;
      e.preventDefault();
      latest.current();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open]);
  return (
    <div className={`split ${open ? 'split-has-detail' : ''} ${open && listFold ? 'split-list-away' : ''} ${className}`} ref={root}>
      <div className="split-list">{list}</div>
      {open && (
        <Closing.Provider value={{ close, unsent }}>
          <div className="split-detail" onInput={() => unsent && setUnsent('')}>
            {children}
          </div>
        </Closing.Provider>
      )}
    </div>
  );
}

/** The top line of what is open: the way back (a phone), the list's fold, its actions, and close. */
export function DetailBar({ backTo, lead, children }: { backTo: string; lead?: ReactNode; children?: ReactNode }) {
  const { close, unsent } = useContext(Closing);
  const [listFold, setListFold] = useFold('ai.list');
  return (
    <div className="task-detail-top">
      <button type="button" className="btn-ghost btn-sm task-back" onClick={close}>
        ← {backTo}
      </button>
      <MarkButton mark="side" className="detail-wide" label={listFold ? 'Show the list' : 'Hide the list'} onClick={() => setListFold(listFold ? '' : 'away')} />
      {lead}
      <div className="detail-actions">{children}</div>
      <MarkButton mark="close" className="detail-wide" label="Close (Esc)" onClick={close} />
      {unsent && (
        <div className="status warn detail-unsent" role="status">
          <span>“{unsent}” is not added yet. Add it, or close again to drop it.</span>
        </div>
      )}
    </div>
  );
}
