/** Checks on a Logs source's fields that decide whether it can be opened. */

/** How far back a "since" reads (`90s`, `15m`, `2h`, `1d`; a bare number is minutes), in seconds;
 *  null when it does not read, 0 when it is empty. */
export function sinceSeconds(text: string): number | null {
  const t = text.trim();
  if (!t) return 0;
  const m = /^(\d+)\s*(s|m|h|d)?$/i.exec(t);
  if (!m) return null;
  const n = Number(m[1]);
  return n * ({ s: 1, m: 60, h: 3600, d: 86_400 } as Record<string, number>)[(m[2] ?? 'm').toLowerCase()];
}

/** What is wrong with a source's custom SLS window, if anything. */
export function slsWindowProblem(f: { slsMinutes: string; slsFrom: string; slsTo: string }): string | null {
  if (f.slsMinutes !== 'custom') return null;
  const from = Date.parse(f.slsFrom);
  const to = f.slsTo ? Date.parse(f.slsTo) : Date.now();
  if (Number.isNaN(from)) return 'Pick when the window starts.';
  if (Number.isNaN(to)) return 'The end of the window does not read as a time.';
  if (from >= to) return 'The window must start before it ends.';
  if (to - from > 7 * 86_400_000) return 'A query looks at most 7 days at once.';
  return null;
}

/** Whether a tab open before a reload starts again by itself. Only a file: reading it costs
 *  nothing and reaches nobody. A command is not run again unasked, an SLS query is billed and
 *  signs in through IDaaS, and a pod's log may be on a production cluster; those wait for Restart. */
export function reopensByItself(kind: string): boolean {
  return kind === 'file';
}

/** A command's parameters as kept in the browser for a reload: one whose name says it holds a
 *  credential (`token`, `password`, `apiKey`…) is left out, so it is never written to disk. */
export function keptParams(params: Record<string, string>, sensitive: (name: string) => boolean): Record<string, string> {
  return Object.fromEntries(Object.entries(params ?? {}).filter(([k]) => !sensitive(k)));
}
