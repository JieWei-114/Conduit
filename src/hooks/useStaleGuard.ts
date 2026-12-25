import { useLayoutEffect, useRef } from 'react';
import { movedScopes, StaleGuard } from '../lib/staleGuard';

/**
 * A `StaleGuard` whose scopes follow what each is connected to: `scopes` maps a scope (a tab's id,
 * or one name for a whole panel) to the server it is on now. When that changes, however it was
 * changed (a saved connection picked, a URL edited by hand), the scope's calls on their way go
 * stale and `onMoved(scope)` clears what is shown of the old server. A scope that is gone (a
 * closed tab) counts as moved.
 */
export function useStaleGuard(scopes: Record<string, string>, onMoved: (scope: string) => void): StaleGuard {
  const guard = useRef<StaleGuard>();
  guard.current ??= new StaleGuard();
  const before = useRef(scopes);
  // before the screen is drawn: the old server's rows are never seen, or clicked, under the new one
  useLayoutEffect(() => {
    const moved = movedScopes(before.current, scopes);
    before.current = scopes;
    for (const s of moved) {
      guard.current!.drop(s);
      onMoved(s);
    }
  });
  return guard.current;
}
