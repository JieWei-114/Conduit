/** Tells an answer that is still wanted from one that comes too late: the user has moved to
 *  another server, key or job since it was asked for, and showing it would put one's data under
 *  the other's name.
 *
 *  A call belongs to a `scope` (a tab, a connection, a key) and is one `what` in it (a list, a
 *  read). Beginning the same `what` again, or dropping the scope, makes the earlier call stale. */
export class StaleGuard {
  private last = new Map<string, Map<string, number>>();
  private n = 0;

  /** Note a call as it is sent; the function returned says, once it answers, whether the answer
   *  is still wanted. */
  begin(scope: string, what = ''): () => boolean {
    const mine = ++this.n;
    let calls = this.last.get(scope);
    if (!calls) this.last.set(scope, (calls = new Map()));
    calls.set(what, mine);
    return () => this.last.get(scope)?.get(what) === mine;
  }

  /** What `scope` asked for (or only its `what`) is no longer wanted. */
  drop(scope: string, what?: string) {
    if (what === undefined) this.last.delete(scope);
    else this.last.get(scope)?.delete(what);
  }
}

/** The scopes of `before` that are gone from `after` or point at something else there. */
export function movedScopes(before: Record<string, string>, after: Record<string, string>): string[] {
  return Object.keys(before).filter((s) => before[s] !== after[s]);
}
