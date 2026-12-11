import { useEffect, useState } from 'react';
import { AI_ARRIVED, aiOpen, type AiArrived } from './assistant';

/** A notice that the AI assistant prepared something in another panel, with a way there: what it
 *  prepares no longer takes the user away from what they are doing. Gone after a while, on Open
 *  or on ×; a newer one takes its place. */
export function AiArrivals({ shown, labelOf }: { shown: string | null; labelOf: (target: string) => string }) {
  const [last, setLast] = useState<(AiArrived & { more: number }) | null>(null);
  useEffect(() => {
    const on = (e: Event) => {
      const a = (e as CustomEvent<AiArrived>).detail;
      // prepared where the user is looking: its note is there already
      if (a.target === shown) return;
      setLast((l) => ({ ...a, more: l ? l.more + 1 : 0 }));
    };
    window.addEventListener(AI_ARRIVED, on);
    return () => window.removeEventListener(AI_ARRIVED, on);
  }, [shown]);
  useEffect(() => {
    if (!last) return;
    const t = setTimeout(() => setLast(null), 12000);
    return () => clearTimeout(t);
  }, [last]);
  if (!last) return null;
  return (
    <div className="ai-arrival" role="status">
      <span>
        The AI assistant prepared something in <b>{labelOf(last.target)}</b>
        {last.note ? `: ${last.note}` : ''}
        {last.more > 0 ? ` (and ${last.more} more)` : ''}
      </span>
      <button
        className="btn-primary btn-sm"
        onClick={() => {
          aiOpen(last.target, last.id);
          setLast(null);
        }}
      >
        Open
      </button>
      <button className="btn-ghost btn-sm" aria-label="Close" title="Close (it waits in its panel)" onClick={() => setLast(null)}>
        ×
      </button>
    </div>
  );
}
