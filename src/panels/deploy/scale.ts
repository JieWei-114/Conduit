/** The most pods a scale asks for: past this it is a typo, not a size. */
export const SCALE_MAX = 10_000;

/** What a scale to `text` pods from `current` would be: refused with why (not a whole number, or
 *  out of range), or allowed with a reminder when it adds many pods at once (ten times as many, or
 *  50 more), which can be a slip of the keyboard. From 0 only the 50 counts: bringing back a
 *  Deployment scaled down to none is ordinary. Empty text is neither. */
export function checkScale(text: string, current: number): { replicas: number | null; error?: string; warn?: string } {
  const t = text.trim();
  if (!t) return { replicas: null };
  if (!/^\d+$/.test(t)) {
    return { replicas: null, error: t.startsWith('-') ? 'The number of pods cannot be negative.' : 'The number of pods is a whole number: 0, 1, 2…' };
  }
  const n = Number(t);
  if (n > SCALE_MAX) return { replicas: null, error: `At most ${SCALE_MAX.toLocaleString('en-US')} pods.` };
  const big = n > current && ((current > 0 && n >= current * 10) || n - current >= 50);
  return { replicas: n, warn: big ? `That adds ${n - current} pods at once (from ${current} to ${n}): check the cluster has room for them.` : undefined };
}
