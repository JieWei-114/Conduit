import { useRef, type ReactNode } from 'react';
import { confirmLabel, useArmedConfirm } from '../hooks/useArmedConfirm';

/**
 * A button for a destructive action that asks for a second click, worded the same in every panel
 * ("Click again to delete"). It disarms on its own, when the pointer or focus leaves, and ignores
 * the second click of a double-click (see useArmedConfirm).
 */
export function ConfirmButton({
  action,
  where,
  onConfirm,
  disabled,
  title,
  className = 'btn-secondary btn-danger',
  children,
}: {
  /** what the second click does, as the armed label says it: "delete", "clear history" */
  action: string;
  /** where it acts, when that matters ("on 127.0.0.1:6381") */
  where?: string;
  onConfirm: () => void;
  disabled?: boolean;
  title?: string;
  className?: string;
  children: ReactNode;
}) {
  const arm = useArmedConfirm();
  const armed = arm.showsArmed('it');
  // where it stood when first pressed
  const at = useRef<DOMRect>();
  return (
    <button
      type="button"
      className={`${className} ${armed ? 'btn-on' : ''}`}
      disabled={disabled}
      title={armed ? confirmLabel(action, where) : title}
      onClick={(e) => {
        if (!arm.isArmed('it')) {
          at.current = e.currentTarget.getBoundingClientRect();
          return arm.arm('it');
        }
        arm.disarm();
        onConfirm();
      }}
      onBlur={arm.disarm}
      onMouseLeave={(e) => {
        // its longer words may have moved it to the next line: then it left the pointer, not the
        // pointer it, and it could never be confirmed
        const r = at.current;
        const still = r && e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom;
        if (!still) arm.disarm();
      }}
    >
      {armed ? confirmLabel(action, where) : children}
    </button>
  );
}
