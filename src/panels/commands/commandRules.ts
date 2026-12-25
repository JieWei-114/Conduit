import rules from './command-rules.json';

const WRITES = new RegExp(rules.writes.join('|'), 'i');
const WRITES_OUTSIDE = new RegExp(rules.writesOutsideQuotes.join('|'), 'i');
const WRITES_STRIP = new RegExp(rules.writesStrip, 'gi');
const QUOTED = new RegExp(rules.quoted, 'g');
/** What in `command` looks like it changes things (`kubectl delete`, `git push`, `rm`, a
 *  redirection into a file), as written, or null: the rule the server holds the assistant to
 *  (`commands::writes`), from the same file. */
export function writesThings(command: string): string | null {
  const shown = (m: RegExpMatchArray | null) => (m ? m[0].trim().slice(0, 40) : null);
  const plain = shown(command.replace(/["'\\]/g, '').match(WRITES));
  if (plain) return plain;
  // a `>` inside quotes is text (a jq filter), not a redirection
  return shown(command.replace(QUOTED, ' ').replace(WRITES_STRIP, ' ').match(WRITES_OUTSIDE));
}

/** The `{{name}}` placeholders in `command`, in order, each once: the same rule as the server's. */
export function placeholders(command: string): string[] {
  const out: string[] = [];
  for (const m of command.matchAll(/\{\{[ \t]*([A-Za-z0-9_.-]+)[ \t]*\}\}/g)) if (!out.includes(m[1])) out.push(m[1]);
  return out;
}

/** Whether `command` can run a value as code or as a command: the rules the server holds the
 *  assistant to (`commands::evaluates`), from the same file. */
const RUNS_VALUES = new RegExp(rules.rules.join('|'), 'i');
export function runsValues(command: string): boolean {
  // quotes and backslashes change nothing about what a tool does with its arguments
  return placeholders(command).length > 0 && RUNS_VALUES.test(command.replace(/["'\\]/g, ''));
}

/** Escape codes that colour a terminal's output: shown here as the plain text they wrap. */
const ANSI = /\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]/g;
export const stripAnsi = (text: string) => text.replace(ANSI, '');
