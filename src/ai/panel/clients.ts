/** The assistant clients the Connect page sets up (`/api/clients`), what each gets from Conduit,
 *  and how to start one with Conduit in each client's own words. */

import type { Written } from './claude';

export type ClientId = 'claude-code' | 'codex' | 'cursor' | 'claude-desktop' | 'antigravity' | 'other';

export const CLIENTS: { id: ClientId; label: string }[] = [
  { id: 'claude-code', label: 'Claude Code' },
  { id: 'codex', label: 'Codex' },
  { id: 'cursor', label: 'Cursor' },
  { id: 'claude-desktop', label: 'Claude Desktop' },
  { id: 'antigravity', label: 'Antigravity' },
  { id: 'other', label: 'Other' },
];

/** One client's files as Conduit reads them now. */
export interface ClientState {
  id: Exclude<ClientId, 'other'>;
  name: string;
  state: 'off' | 'on' | 'changed';
  changes: string[];
  files: { path: string; what: string; exists: boolean }[];
  hooks: boolean;
}

export interface ClientsValue {
  clients: ClientState[];
  /** why Connect cannot write now (Conduit run from its disk image), if it cannot */
  problem: string | null;
  home: string | null;
  /** Conduit's own program, which the entries run (the hook helper, Claude Desktop's bridge) */
  helper: string | null;
}

export interface Done {
  done: { written: Written[]; notes: string[] };
  state: ClientState | null;
}

export interface RulesState {
  path: string;
  exists: boolean;
  has: boolean;
  problem: string | null;
  adds: string;
  creates: boolean;
}

/** Call `/api/clients`: its value, or an Error saying why not. */
export async function clientsCall<T>(method: 'GET' | 'POST', path: string, body?: unknown): Promise<T> {
  let r: Response;
  try {
    r = await fetch(`/api/clients${path}`, {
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

/** What a client gets from Conduit, row by row: whether it does (`yes`), only partly, or not,
 *  and what to do instead where it does not. */
export type Has = 'yes' | 'partly' | 'no';
export interface Capability {
  row: string;
  has: Has;
  how: string;
  instead?: string;
}

export const CAPABILITY_ROWS = ['Tools', 'Notice at session start', 'After a compact', 'After a clear', 'End recorded', 'Each chat kept apart', 'Start prompts'] as const;

const ASK_BRIEFING = 'Ask it to call Conduit’s briefing.';
const ASK_AGAIN = 'After a compaction, ask it to call briefing with again: true.';

export const CAPABILITIES: Record<ClientId, Capability[]> = {
  'claude-code': [
    { row: 'Tools', has: 'yes', how: 'Every tool, over HTTP.' },
    { row: 'Notice at session start', has: 'yes', how: 'Its SessionStart hook tells it to call briefing, with its chat key.' },
    { row: 'After a compact', has: 'yes', how: 'Marked on the task (PreCompact); the start hook after it brings the rules back.' },
    { row: 'After a clear', has: 'yes', how: 'The start hook after /clear brings the rules back; the conversation goes on under its new key.' },
    { row: 'End recorded', has: 'yes', how: 'Its SessionEnd hook ends the session, with why.' },
    { row: 'Each chat kept apart', has: 'yes', how: 'Each session has its key (hooks), and its process (the headers helper).' },
    { row: 'Start prompts', has: 'yes', how: '/mcp__conduit__start, /mcp__conduit__wrap-up, and each skill as /mcp__conduit__<skill>.' },
  ],
  codex: [
    { row: 'Tools', has: 'yes', how: 'Every tool, over HTTP.' },
    { row: 'Notice at session start', has: 'yes', how: 'Its SessionStart hook tells it to call briefing, with its chat key.' },
    { row: 'After a compact', has: 'yes', how: 'Marked on the task (PreCompact); the start hook after it brings the rules back.' },
    { row: 'After a clear', has: 'yes', how: 'The start hook after a clear brings the rules back.' },
    { row: 'End recorded', has: 'yes', how: 'Its SessionEnd hook ends the session.' },
    { row: 'Each chat kept apart', has: 'yes', how: 'Each session has its key, from its hooks.' },
    { row: 'Start prompts', has: 'no', how: 'Codex offers no MCP prompts as commands.', instead: 'Say “call Conduit’s briefing” (or name a skill: “use Conduit’s rollback skill”).' },
  ],
  cursor: [
    { row: 'Tools', has: 'yes', how: 'Every tool, over HTTP.' },
    { row: 'Notice at session start', has: 'yes', how: 'Its sessionStart hook tells it to call briefing, with its chat key.' },
    { row: 'After a compact', has: 'partly', how: 'Marked on the task (preCompact); nothing tells it afterwards.', instead: ASK_AGAIN },
    { row: 'After a clear', has: 'yes', how: 'A new chat starts with its own notice.' },
    { row: 'End recorded', has: 'yes', how: 'Its sessionEnd hook ends the session.' },
    { row: 'Each chat kept apart', has: 'yes', how: 'Each chat has its key, from its hooks.' },
    { row: 'Start prompts', has: 'no', how: 'Not offered as commands.', instead: 'Say “call Conduit’s briefing”, or add the rules file below.' },
  ],
  'claude-desktop': [
    { row: 'Tools', has: 'yes', how: 'Every tool, through Conduit’s own bridge (no Node.js needed).' },
    { row: 'Notice at session start', has: 'no', how: 'Claude Desktop runs no hooks.', instead: 'Start a chat from the + menu: conduit › start, or ' + ASK_BRIEFING.toLowerCase() },
    { row: 'After a compact', has: 'no', how: 'Nothing tells it.', instead: ASK_AGAIN },
    { row: 'After a clear', has: 'no', how: 'A new chat is not announced.', instead: 'Start it from the + menu (conduit › start).' },
    { row: 'End recorded', has: 'partly', how: 'When Claude Desktop quits (its connection closes); a chat left open ends after 30 quiet minutes.' },
    { row: 'Each chat kept apart', has: 'partly', how: 'No chat key: each chat’s first briefing opens a conversation of its own.', instead: 'Call briefing once at the start of each chat.' },
    { row: 'Start prompts', has: 'yes', how: 'In the + menu: conduit › start, wrap-up, and each skill.' },
  ],
  antigravity: [
    { row: 'Tools', has: 'yes', how: 'Every tool, over HTTP.' },
    { row: 'Notice at session start', has: 'yes', how: 'Its SessionStart hook tells it to call briefing, with its chat key.' },
    { row: 'After a compact', has: 'no', how: 'Antigravity has no compaction hook.', instead: ASK_AGAIN },
    { row: 'After a clear', has: 'yes', how: 'A new conversation starts with its own notice.' },
    { row: 'End recorded', has: 'partly', how: 'No end hook: when Antigravity quits, or after 30 quiet minutes.' },
    { row: 'Each chat kept apart', has: 'yes', how: 'Each conversation has its key, from its hook.' },
    { row: 'Start prompts', has: 'no', how: 'Not offered as commands.', instead: 'Say “call Conduit’s briefing”, or add GEMINI.md below.' },
  ],
  other: [
    { row: 'Tools', has: 'yes', how: 'Every tool, for any client that speaks MCP over HTTP (streamable HTTP).' },
    { row: 'Notice at session start', has: 'no', how: 'Unless it runs hooks Conduit knows.', instead: ASK_BRIEFING },
    { row: 'After a compact', has: 'no', how: 'Nothing tells it.', instead: ASK_AGAIN },
    { row: 'After a clear', has: 'no', how: 'Nothing tells it.', instead: ASK_BRIEFING },
    { row: 'End recorded', has: 'partly', how: 'When its connection closes, or after 30 quiet minutes.' },
    { row: 'Each chat kept apart', has: 'partly', how: 'Each chat’s first briefing opens a conversation of its own.' },
    { row: 'Start prompts', has: 'partly', how: 'If it offers MCP prompts: start, wrap-up, and each skill.' },
  ],
};

/** The rules file Add writes into a project, by client; none where the client reads none. */
export const RULES_FILE: Record<ClientId, string | null> = {
  'claude-code': 'CLAUDE.md',
  codex: 'AGENTS.md',
  cursor: '.cursor/rules/conduit.mdc',
  'claude-desktop': null,
  antigravity: 'GEMINI.md',
  other: 'AGENTS.md',
};

/** How to begin with Conduit in a client, in its own words: the start prompt where it offers
 *  MCP prompts as commands, else what to say. */
export function startHint(client: ClientId): { prompt: string | null; say: string } {
  switch (client) {
    case 'claude-code':
      return { prompt: '/mcp__conduit__start', say: 'and /mcp__conduit__wrap-up ends it with the summary and a look back.' };
    case 'claude-desktop':
      return { prompt: '+ › conduit › start', say: 'from the + menu in a new chat; wrap-up is there too.' };
    case 'other':
      return { prompt: null, say: 'Ask it to call Conduit’s briefing first.' };
    default:
      return { prompt: null, say: 'Its hooks tell it to call Conduit’s briefing; if it does not, ask it to.' };
  }
}

/** Where a skill is offered as a command, client by client. */
export function skillHint(prompt: string): { client: string; how: string }[] {
  return [
    { client: 'Claude Code', how: `/mcp__conduit__${prompt}` },
    { client: 'Claude Desktop', how: `+ › conduit › ${prompt}` },
    { client: 'Codex, Cursor, Antigravity', how: `ask: “use Conduit’s ${prompt} skill”` },
  ];
}

/** The state of a client as a badge says it. */
export function stateWords(s: ClientState['state']): { text: string; tone: 'ok' | 'warn' | '' } {
  if (s === 'on') return { text: 'Connected', tone: 'ok' };
  if (s === 'changed') return { text: 'Connected, changed since', tone: 'warn' };
  return { text: 'Not connected', tone: '' };
}
