import type { ReactNode } from 'react';
import { aiNotNow, type AiTag } from './assistant';

/** The note on something the AI assistant prepared: what it is for and what the user does next,
 *  with Not now (the assistant is told) and, where the user's own work was replaced, Put back. */
export function AiNote({ tag, children, putBack }: { tag: AiTag; children: ReactNode; putBack?: { label: string; onClick: () => void } | null }) {
  return (
    <div className="status warn ai-note" role="status">
      <span>
        Prepared by the AI assistant{tag.note ? `: ${tag.note}` : ''}. {children}
      </span>
      <span className="ai-note-actions">
        {putBack && (
          <button className="btn-ghost btn-sm" onClick={putBack.onClick}>
            {putBack.label}
          </button>
        )}
        <button className="btn-ghost btn-sm" title="Tell the assistant you turned it down; nothing is run or saved" onClick={() => aiNotNow(tag.id)}>
          Not now
        </button>
      </span>
    </div>
  );
}
