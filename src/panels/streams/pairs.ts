/**
 * Kafka headers and Pulsar properties as typed: one `name: value` per line. A line that is not
 * one (no colon, nothing before it) is reported rather than silently left out of what is sent,
 * and so is a name typed twice where only one value can go (Pulsar properties are a map).
 */
export interface Pairs {
  pairs: [string, string][];
  /** what is wrong, one entry per bad line, ready to show; empty when every line reads */
  problems: string[];
}

export function parsePairs(text: string, { what, unique }: { what: string; unique: boolean }): Pairs {
  const pairs: [string, string][] = [];
  const problems: string[] = [];
  const seen = new Set<string>();
  text.split('\n').forEach((raw, i) => {
    const line = raw.trim();
    if (!line) return;
    const at = line.indexOf(':');
    const n = i + 1;
    if (at < 0) return problems.push(`${what} line ${n} has no colon: write it as name: value`);
    const name = line.slice(0, at).trim();
    if (!name) return problems.push(`${what} line ${n} has no name before its colon`);
    if (unique && seen.has(name)) return problems.push(`${what} line ${n} names ${name} again: each name takes one value`);
    seen.add(name);
    pairs.push([name, line.slice(at + 1).trim()]);
  });
  return { pairs, problems };
}
