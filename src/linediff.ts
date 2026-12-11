// A line-by-line diff (Myers): the fewest lines removed and added to turn `a` into `b`.

export interface DiffLine {
  op: ' ' | '-' | '+';
  text: string;
  /** its line number in a (for ' ' and '-') and in b (for ' ' and '+'), from 1 */
  a?: number;
  b?: number;
}

/** Edits past which the diff gives up (`null`): two files that different are read side by side,
 *  and the search's memory grows with the square of this. */
const MAX_EDITS = 2000;

export function diffLines(a: string[], b: string[]): DiffLine[] | null {
  const n = a.length;
  const m = b.length;
  const max = Math.min(n + m, MAX_EDITS);
  const offset = max + 1;
  let v = new Int32Array(2 * max + 3);
  const trace: Int32Array[] = [];
  let found = false;
  for (let d = 0; d <= max && !found; d++) {
    trace.push(v.slice());
    const next = v.slice();
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[offset + k - 1] < v[offset + k + 1]) ? v[offset + k + 1] : v[offset + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x++;
        y++;
      }
      next[offset + k] = x;
      if (x >= n && y >= m) {
        found = true;
        break;
      }
    }
    v = next;
  }
  if (!found) return null;
  trace.push(v);
  // walk back from the end through each step's furthest points
  const out: DiffLine[] = [];
  let x = n;
  let y = m;
  for (let d = trace.length - 2; d >= 0; d--) {
    const vd = trace[d];
    const k = x - y;
    const prevK = k === -d || (k !== d && vd[offset + k - 1] < vd[offset + k + 1]) ? k + 1 : k - 1;
    const prevX = vd[offset + prevK];
    const prevY = prevX - prevK;
    while (x > prevX && y > prevY) {
      out.push({ op: ' ', text: a[x - 1], a: x, b: y });
      x--;
      y--;
    }
    if (d > 0) {
      if (x === prevX) out.push({ op: '+', text: b[y - 1], b: y });
      else out.push({ op: '-', text: a[x - 1], a: x });
    }
    x = prevX;
    y = prevY;
  }
  return out.reverse();
}
