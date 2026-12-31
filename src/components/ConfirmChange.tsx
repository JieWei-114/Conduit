import { useEffect, useRef, type ReactNode } from 'react';

/** A confirmation of a change to something running: what, where (production in red), the
 *  assistant's note when it asked for it, and the one button that does it. Cancel has the focus,
 *  so an Enter pressed by habit does nothing; Esc cancels, and so does a click outside unless
 *  `hold`. `extra` is a second way to say yes. */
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
  cancel: cancelText = 'Cancel',
  extra,
  hold,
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
  cancel?: string;
  extra?: { label: string; title?: string; onClick: () => void };
  hold?: boolean;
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
    <div className="modal" onClick={() => !busy && !hold && onCancel()}>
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
            {cancelText}
          </button>
          {extra && (
            <button className="btn-secondary" disabled={busy || !ready} title={extra.title} onClick={extra.onClick}>
              {extra.label}
            </button>
          )}
          <button className={prod ? 'btn-primary btn-danger-solid' : 'btn-primary'} disabled={busy || !ready} onClick={onConfirm}>
            {busy ? 'Working…' : confirm}
          </button>
        </div>
      </div>
    </div>
  );
}
