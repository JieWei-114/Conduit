/** Claude Code's MCP servers and plugins, as the backend reads them (`/api/claude`), and what
 *  the "MCP & plugins" page keeps of its own: the project folders it manages and the one-line
 *  descriptions the user writes (in the window's saved data, conduit-data.json). */

export type Scope = 'local' | 'project' | 'user';

export interface SourceFile {
  id: string;
  label: string;
  path: string;
  exists: boolean;
  error: string | null;
  shared: boolean;
}

export interface Server {
  key: string;
  name: string;
  origin: 'user' | 'local' | 'project' | 'plugin' | 'managed';
  plugin: string | null;
  transport: string;
  target: string;
  env: string[];
  headers: string[];
  file: string;
  state: 'on' | 'off' | 'pending' | 'untrusted' | 'blocked' | 'replaced' | 'plugin-off';
  on: boolean;
  why: string;
  setIn: string | null;
  toggle: 'perProject' | 'mcpjson' | 'none';
  locked: string | null;
  description: string | null;
}

export interface Plugin {
  id: string;
  name: string;
  marketplace: string;
  installed: boolean;
  installScope: string | null;
  version: string | null;
  description: string | null;
  on: boolean;
  why: string;
  setIn: string | null;
  settings: { file: string; scope: string; on: boolean }[];
  servers: string[];
  locked: string | null;
  error: string | null;
}

export interface Inventory {
  /** the project folder as a real path (links and `..` resolved) */
  project: string | null;
  /** the folder as the page asked for it */
  asked: string | null;
  /** what Claude Code keeps the folder's choices under in ~/.claude.json: its repository's root */
  key: string | null;
  /** whether Claude Code trusts the folder (null: no project) */
  trusted: boolean | null;
  files: SourceFile[];
  servers: Server[];
  plugins: Plugin[];
  connectors: { offHere: string[]; allOffIn: string | null };
  enableAllIn: string | null;
  knownProjects: string[];
  localIgnored: boolean | null;
  targets: { local: string | null; project: string | null; user: string; global: string };
  home: string | null;
}

export interface Reach {
  reachable: boolean;
  needsAuth: boolean;
  tools: number | null;
  toolNames: string[];
  server: string | null;
  description: string | null;
  error: string | null;
  ms: number;
}

/** What a check would run or reach, exactly as its definition writes it, asked before it runs. */
export interface Ask {
  kind: 'command' | 'url';
  text: string;
  cwd: string | null;
  /** variables filled in from the login shell: names */
  vars: string[];
  env: string[];
  headers: string[];
  why: string;
  /** a yes is remembered for this exact definition */
  remember: boolean;
  fingerprint: string;
}

/** A check's answer: what it learned, or what to ask first. */
export type CheckAnswer = Reach | { ask: Ask };

export function isAsk(a: CheckAnswer): a is { ask: Ask } {
  return 'ask' in a;
}

export interface Written {
  path: string;
  backup: string | null;
  created: boolean;
}

/** Call `/api/claude`: its value, or an Error saying why not. */
export async function claudeCall<T>(method: 'GET' | 'POST', path: string, body?: unknown): Promise<T> {
  let r: Response;
  try {
    r = await fetch(`/api/claude${path}`, {
      method,
      headers: body === undefined ? undefined : { 'content-type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch (e) {
    throw new Error(`Conduit's server did not answer (${(e as Error).message || e})`);
  }
  const text = await r.text();
  let d: any;
  try {
    d = JSON.parse(text);
  } catch {
    throw new Error(`Conduit's server answered ${r.status}: ${text.slice(0, 200)}`);
  }
  if (!d.ok) throw new Error(d.error ?? `Conduit's server answered ${r.status}`);
  return d.value as T;
}

/** What the page keeps between visits. */
export interface Kept {
  /** project folders to manage, in the order added */
  projects: string[];
  /** the one picked; null: the user scope alone */
  project: string | null;
  /** what the user wrote about a server or plugin, by its key ('' is "left empty on purpose") */
  notes: Record<string, string>;
  /** what a server said it does when it was checked, by its key */
  found: Record<string, string>;
}

export const LS_CLAUDE = 'conduit.claude.v1';

/** The kept data, whatever the saved text holds: anything unreadable or of the wrong kind is
 *  left out rather than breaking the page. */
export function readKept(text: string | null): Kept {
  const empty: Kept = { projects: [], project: null, notes: {}, found: {} };
  if (!text) return empty;
  let v: any;
  try {
    v = JSON.parse(text);
  } catch {
    return empty;
  }
  if (!v || typeof v !== 'object') return empty;
  const strings = (o: unknown): Record<string, string> =>
    o && typeof o === 'object' ? Object.fromEntries(Object.entries(o as Record<string, unknown>).filter(([, x]) => typeof x === 'string') as [string, string][]) : {};
  const projects = Array.isArray(v.projects) ? [...new Set(v.projects.filter((p: unknown): p is string => typeof p === 'string' && p.trim() !== ''))] : [];
  return {
    projects: projects as string[],
    project: typeof v.project === 'string' && projects.includes(v.project) ? v.project : null,
    notes: strings(v.notes),
    found: strings(v.found),
  };
}

/** A path as the page shows it: under the home folder as `~/…`. */
export function tilde(path: string | null | undefined, home: string | null | undefined): string {
  if (!path) return '';
  if (home && (path === home || path.startsWith(`${home}/`))) return `~${path.slice(home.length)}`;
  return path;
}

/** The one-line description shown for a row: the user's own, else what the server or plugin
 *  says it does, else what a check learned. */
export function descriptionOf(key: string, own: string | null, kept: Kept): { text: string; mine: boolean } {
  if (key in kept.notes) return { text: kept.notes[key], mine: true };
  return { text: own ?? kept.found[key] ?? '', mine: false };
}
