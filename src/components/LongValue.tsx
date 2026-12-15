import { useCallback, useMemo, useState } from 'react';
import { createPortal } from 'react-dom';
import { useDialog } from '../hooks/useDialog';
import { CopyButton } from './AttemptLog';
import { tryJson } from './ui';

/** How much of a value a feed row or a Redis value shows before "Show all": a screenful. */
export const CLIP_CHARS = 1000;
/** How much a table cell shows before it opens the full value, as a DB result cell does. */
export const CELL_CHARS = 80;

/** A size in bytes as people read it: 820 B, 5.1 KB, 2.3 MB. */
export function sizeOf(text: string): string {
  const n = new TextEncoder().encode(text).length;
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/** The first `limit` characters of `text` with an ellipsis, or null when it fits whole. Cut at a
 *  character, not inside a surrogate pair. */
export function clipText(text: string, limit: number): string | null {
  if (text.length <= limit) return null;
  const cut = Array.from(text.slice(0, limit + 1)).slice(0, -1).join('');
  return `${cut}…`;
}

/** The full value in a dialog, with Copy: what a DB result cell opens, shared by the panels that
 *  show values too long to show whole (Redis, Kafka, Pulsar). */
export function ValueDialog({ title, text, copyText, onClose }: { title: string; text: string; copyText?: string; onClose: () => void }) {
  const ref = useDialog(true, onClose);
  // on the body, not inside the row: a scrolling or contained ancestor (a feed, a table cell)
  // would clip a fixed overlay to itself
  return createPortal(
    <div className="modal" onClick={onClose}>
      <div className="modal-box" ref={ref} role="dialog" aria-modal="true" aria-label={title} tabIndex={-1} onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <span className="out-title">{title}</span>
          <span className="count">{sizeOf(copyText ?? text)}</span>
          <span className="spacer" />
          <CopyButton label="Copy value" title="Copy the full value" text={copyText ?? text} />
          <button className="btn-ghost btn-sm" onClick={onClose} title="Close (Esc)">
            Close
          </button>
        </div>
        <pre className="cell-json">{text}</pre>
      </div>
    </div>,
    document.body,
  );
}

/**
 * A value that may be long: shown whole when it fits in `limit` characters, otherwise its start
 * and a "Show all" that opens the full value (formatted as JSON when `pretty` and it is JSON) in
 * a dialog with Copy. `cell`: inline in a table cell, as a DB result cell (the cut text itself
 * opens the dialog); otherwise a block (`pre`) with the button under it.
 */
export function LongValue({
  text,
  pretty = true,
  limit,
  cell = false,
  title = 'Value',
  className,
}: {
  text: string;
  pretty?: boolean;
  limit?: number;
  cell?: boolean;
  title?: string;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  const max = limit ?? (cell ? CELL_CHARS : CLIP_CHARS);
  // a cell is cut by its raw length, as a DB cell: a short JSON value still shows formatted
  const cellCut = cell && text.length > max;
  // worked out once per value, not on every render: a Redis page draws 500 of these, and a value
  // can be megabytes. A cut cell shows its raw start, so it is formatted only when opened.
  const shown = useMemo(() => (cellCut && !open ? text : ((pretty ? tryJson(text) : null) ?? text)), [text, pretty, cellCut, open]);
  const clipped = useMemo(() => clipText(cell ? text : shown, max), [cell, text, shown, max]);
  const oneLine = useMemo(() => (cellCut ? (clipText(text.replace(/\s+/g, ' '), max) ?? text) : ''), [cellCut, text, max]);
  const size = useMemo(() => (clipped ? sizeOf(text) : ''), [clipped, text]);
  const dialog = open && <ValueDialog title={title} text={shown} copyText={text} onClose={close} />;
  if (cell) {
    if (!clipped) return shown !== text ? <pre className="cell-json">{shown}</pre> : <>{text}</>;
    return (
      <>
        <span
          className="cell-click"
          role="button"
          tabIndex={0}
          title={`Click or press Enter to see the full value (${size})`}
          onClick={() => setOpen(true)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              setOpen(true);
            }
          }}
        >
          {/* one line, as a DB cell: the dialog shows it formatted */}
          {oneLine}
        </span>
        {dialog}
      </>
    );
  }
  return (
    <>
      <pre className={className}>{clipped ?? shown}</pre>
      {clipped && (
        <button type="button" className="btn-ghost btn-sm long-more" title="Open the full value with Copy" onClick={() => setOpen(true)}>
          Show all · {size}
        </button>
      )}
      {dialog}
    </>
  );
}
