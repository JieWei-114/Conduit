import { diffLines } from '../../lib/lineDiff';
import { MASK } from '../../lib/share';

export interface ShownLine {
  op: ' ' | '-' | '+';
  /** the line as shown: its masked form unless secrets are shown */
  text: string;
  a?: number;
  b?: number;
  /** a removed or added line whose difference is in a value shown masked */
  hidden?: boolean;
}

/**
 * The text diff of two sources: worked out on the texts as read, so a changed secret or URL line
 * (`db.url` from host db to db-prod) counts as changed whether or not secrets are shown, and
 * shown with each line's masked form unless `reveal`. The masked texts keep the lines of the
 * texts as read (the server masks in place), so line n of one is line n of the other.
 *
 * `undefined`: a side is missing; `null`: too different to diff line by line; `'unmasked'`: a
 * side has no masked form (or one that does not line up), so it shows only with secrets shown.
 */
export function shownDiff(
  a: { text?: string; maskedText?: string } | undefined,
  b: { text?: string; maskedText?: string } | undefined,
  reveal: boolean,
): ShownLine[] | null | undefined | 'unmasked' {
  if (a?.text == null || b?.text == null) return undefined;
  const ra = a.text.split('\n');
  const rb = b.text.split('\n');
  const ma = a.maskedText?.split('\n');
  const mb = b.maskedText?.split('\n');
  if (!reveal && (!ma || !mb || ma.length !== ra.length || mb.length !== rb.length)) return 'unmasked';
  const d = diffLines(ra, rb);
  if (!d) return null;
  return d.map((l) => {
    if (reveal) return l;
    const text = l.op === '+' ? mb![l.b! - 1] : ma![l.a! - 1];
    return { ...l, text, hidden: l.op !== ' ' && text.includes(MASK) };
  });
}
