import { useEffect, useRef, useState } from 'react';

/**
 * A save button that asks for a name in place.
 *
 * The row stays a single button until saving is actually wanted, so an
 * occasional action costs no permanent field, and the naming step still happens
 * inside the app rather than in a webview dialog.
 *
 * `canSave` runs before the name is asked for: being told the host is empty
 * after typing a name is worse than being told instead of being asked.
 */
export function SaveAs({
  label = 'Save',
  placeholder = 'Name to save as',
  suggested = '',
  startOpen = false,
  existing,
  current,
  canSave,
  onSave,
  onMessage,
}: {
  label?: string;
  placeholder?: string;
  /** Prefilled name, for re-saving something already named. */
  suggested?: string;
  /** Open with the name field showing, when naming is the very next step (a first environment). */
  startOpen?: boolean;
  /** The names already saved: saving under one of them asks once more, since it replaces what is
   *  there, password and all. `current`, the one open now, is saved over without asking. */
  existing?: string[];
  current?: string;
  /** Return a reason saving is not possible yet, or null when it is. */
  canSave?: () => string | null;
  /**
   * Commit the name. Return a confirmation to show, or void. Return `{ keepOpen }` to show a
   * message and leave the name field open, e.g. when the name is taken.
   */
  onSave: (name: string) => string | void | { keepOpen: string };
  /** Where to report the reason, the confirmation, and a missing name; `bad` for what stopped
   *  the save (a reason, a taken name), so it shows in the error colour. */
  onMessage?: (message: string, bad?: boolean) => void;
}) {
  const [naming, setNaming] = useState(startOpen);
  const [name, setName] = useState(suggested);
  /** a taken name the user was told of: saving it again replaces it */
  const [replacing, setReplacing] = useState('');
  const field = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (naming) field.current?.focus();
  }, [naming]);

  const begin = () => {
    const reason = canSave?.();
    if (reason) return onMessage?.(reason, true);
    setName(suggested);
    setReplacing('');
    setNaming(true);
  };

  const commit = () => {
    const trimmed = name.trim();
    if (!trimmed) return onMessage?.('Type a name to save it under', true);
    if (existing?.includes(trimmed) && trimmed !== current && trimmed !== replacing) {
      setReplacing(trimmed);
      return onMessage?.(`"${trimmed}" already exists. Press ${label} again to replace it.`, true);
    }
    setReplacing('');
    const confirmation = onSave(trimmed);
    if (typeof confirmation === 'object') return onMessage?.(confirmation.keepOpen, true);
    setNaming(false);
    setName('');
    if (confirmation) onMessage?.(confirmation);
  };

  const cancel = () => {
    setNaming(false);
    setName('');
  };

  if (!naming) {
    return (
      <button className="btn-secondary" onClick={begin} title="Save these settings under a name">
        {label}
      </button>
    );
  }

  return (
    <>
      <input
        ref={field}
        className="save-name"
        placeholder={placeholder}
        value={name}
        spellCheck={false}
        onChange={(e) => {
          setName(e.target.value);
          setReplacing('');
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
          if (e.key === 'Escape') cancel();
        }}
      />
      <button className="btn-primary" onClick={commit} title="Save under this name">
        {label}
      </button>
      <button className="btn-ghost" onClick={cancel} title="Cancel (Esc)">
        Cancel
      </button>
    </>
  );
}
