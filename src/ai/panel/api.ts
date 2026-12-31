import { useEffect, useRef, useState } from 'react';
import { plural } from '../../lib/text';
import { StreamSource } from '../../lib/streams';

/** The AI panel's data, as the backend gives it (`/api/ai-panel`). */

export type Status = 'open' | 'in_progress' | 'blocked' | 'done' | 'wont_do';

export interface Step {
  id: string;
  text: string;
  done: boolean;
}

export interface Link {
  id: string;
  kind: string;
  ref: string;
  label: string;
}

export interface Task {
  id: string;
  /** its short number, T12: what the user says to the assistant */
  ref: string;
  title: string;
  details: string;
  status: Status;
  blockedReason: string;
  topic: string | null;
  /** the task it is part of, by number (T12): a sub-task */
  parent: string | null;
  /** its sub-tasks still open, and all of them */
  subOpen: number;
  subTotal: number;
  priority: number;
  due: string | null;
  resolution: string;
  resolutionBy: string | null;
  /** where it stands, for whoever picks it up next */
  handoff: string;
  handoffAt: string | null;
  handoffBy: string | null;
  /** the latest lines of its handoff log, newest first, and how many it holds */
  handoffLog: HandoffLine[];
  handoffLines: number;
  /** the next step: from the lines added since its handoff was written, else from it */
  next: string | null;
  /** not raised as needing a look until this day (YYYY-MM-DD): "still on it" */
  snoozeUntil: string | null;
  aiMayEdit: boolean;
  tags: string[];
  steps: Step[];
  links: Link[];
  createdBy: string;
  createdAt: string;
  updatedAt: string;
  closedAt: string | null;
  closedBy: string | null;
}

/** A line of a task's handoff log: one a writer added, or one Conduit noted when a session was
 *  cut off, compacted, cleared or ended. */
export interface HandoffLine {
  id: number;
  at: string;
  by: string;
  /** the session's project or client as it was then */
  who?: string;
  kind: 'note' | 'interrupted' | 'compact' | 'cleared' | 'ended';
  text: string;
}

export interface Note {
  id: string;
  /** its short number, N12 */
  ref: string;
  kind: NoteKind;
  title: string;
  body: string;
  answer: string;
  /** a question's: open, answered, or withdrawn (the assistant took it back); a note's: empty */
  status: '' | 'open' | 'answered' | 'withdrawn';
  answeredAt: string | null;
  answeredBy: string | null;
  topic: string | null;
  /** a question asked of the user: its inbox item, and whether it waits there now */
  inboxId: string | null;
  asked: boolean;
  /** a lesson: how many times it was learned */
  recurrences: number;
  /** knowledge naming a file that is gone */
  stale: string | null;
  /** the user's alone: the assistant never reads it */
  hidden: boolean;
  createdBy: string;
  createdAt: string;
  updatedAt: string;
}

/** A note close in meaning to what was searched for, though without its words. */
export interface NearNote extends Note {
  /** the part of it that is closest */
  passage: string;
  /** 0 to 1 */
  closeness: number;
}

/** A file Conduit keeps and reads (or a web page). */
export interface Source {
  id: number;
  /** its short number, F3 */
  ref: string;
  name: string;
  kind: string;
  size: number;
  addedAt: string;
  state: 'reading' | 'ready' | 'error';
  error: string;
  pages: number;
  read: number;
  /** pages read from a picture */
  seen: number;
  hidden: boolean;
  /** a web page's address */
  url: string;
  /** in the user's knowledge; else one chat's in Henchmen, and not found by Ask */
  shared: boolean;
}
export interface SourcePage {
  n: number;
  label: string;
  begins: string;
  seen: boolean;
}

/** Search by meaning: how it stands. Sizes in bytes, the rest in notes. */
export interface Meaning {
  supported: boolean;
  state: 'off' | 'downloading' | 'reading' | 'ready' | 'error';
  error: string;
  size: number;
  got: number;
  toRead: number;
  read: number;
}

export interface Topic {
  name: string;
  open: number;
  total: number;
  /** what it holds besides tasks */
  knowledge: number;
  notes: number;
  summaries: number;
}

export interface HistoryEntry {
  id: number;
  at: string;
  by: string;
  field: string;
  before: string | null;
  after: string | null;
}

export interface InboxItem {
  id: string;
  kind: 'question' | 'proposal' | 'field';
  status: string;
  title: string;
  body: any;
  blocking: boolean;
  taskId: string | null;
  sessionId: string | null;
  answer: any;
  createdAt: string;
  handledAt: string | null;
  /** A waiting proposal's task or note as it is now. */
  now?: Record<string, unknown>;
  /** A waiting proposal's task or note was deleted since. */
  gone: boolean;
  /** where it came from: the session's client and project, the topic it is about */
  from?: { client: string | null; project: string | null; topic: string | null };
}

/** A note or a task in the recycle bin: restorable until `purgeAt` (30 days after it went). */
export interface Binned {
  id: string;
  kind: 'note' | 'task';
  /** its number as it was (N12, T3): it gets it back */
  ref: string;
  /** a note's kind; a task's status */
  of: string;
  title: string;
  /** a note's text (a question's answer under it), a task's details */
  text: string;
  topic: string | null;
  /** why it went: the proposal's reason, or what became of it; empty when the user deleted it */
  reason: string;
  /** `you`, or `assistant, approved by you` */
  deletedBy: string;
  deletedAt: string;
  purgeAt: string;
  /** a task's sub-tasks deleted with it */
  subtasks: number;
}

export const STATUSES: { id: Status; label: string }[] = [
  { id: 'open', label: 'Open' },
  { id: 'in_progress', label: 'In progress' },
  { id: 'blocked', label: 'Blocked' },
  { id: 'done', label: 'Done' },
  { id: 'wont_do', label: "Won't do" },
];

export const PRIORITIES = ['None', 'Low', 'Medium', 'High', 'Urgent'];

export const closed = (s: Status) => s === 'done' || s === 'wont_do';

/** Call the panel's backend: its value, or an Error saying why not. */
export async function call<T>(method: 'GET' | 'POST' | 'PATCH' | 'DELETE', path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  return answered<T>({
    method,
    headers: body === undefined ? undefined : { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
  }, path);
}

/** Give Conduit a file to keep and read; `had`: it has the very same one already. */
export const sendFile = (f: File) => answered<{ had: boolean; file: Source }>({ method: 'POST', headers: { 'content-type': 'application/octet-stream' }, body: f }, `/sources?name=${encodeURIComponent(f.name)}`);

/** A definition in the user's code. */
export interface CodeDef {
  name: string;
  kind: string;
  /** file:line */
  at: string;
  head: string;
  doc?: string | null;
  test?: boolean | null;
  usedBy?: { name: string; at: string; test?: boolean | null }[];
  usedByAll?: number;
  uses?: { name: string; at: string; test?: boolean | null }[];
}
export interface CodeFolder {
  path: string;
  name: string;
  files: number;
  lines: number;
  definitions: number;
  cut: boolean;
  error: string | null;
}
/** The code map's own routes, answered as the panel's are. */
export const callCode = <T,>(method: string, path: string, body?: unknown) =>
  answered<T>({ method, headers: body === undefined ? undefined : { 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) }, path, '/api/code');

/** What a route answers (`{ ok, value }`), or its error in words. */
export async function answered<T>(how: RequestInit, path: string, base = '/api/ai-panel'): Promise<T> {
  let r: Response;
  try {
    r = await fetch(`${base}${path}`, how);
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

// one stream for the whole panel: each page says what it reads again
type Listener = (what: string) => void;
const listeners = new Set<Listener>();
let stream: StreamSource | null = null;
let retry: ReturnType<typeof setTimeout> | undefined;

function connect() {
  stream = new StreamSource('/api/ai-panel/events');
  stream.addEventListener('changed', (e) => {
    const what = JSON.parse((e as MessageEvent).data).what as string;
    listeners.forEach((l) => l(what));
  });
  // opened again after a drop: anything may have changed meanwhile
  stream.onopen = () => listeners.forEach((l) => l('all'));
  stream.onerror = () => {
    if (stream?.readyState !== StreamSource.CLOSED) return;
    stream = null;
    retry = setTimeout(() => listeners.size && connect(), 3000);
  };
}

/** Call `fn` whenever one of `kinds` changes (or everything may have). */
export function useChanges(kinds: string[], fn: () => void) {
  const latest = useRef(fn);
  latest.current = fn;
  const key = kinds.join(',');
  useEffect(() => {
    const l: Listener = (what) => (what === 'all' || key.split(',').includes(what)) && latest.current();
    listeners.add(l);
    if (!stream) connect();
    return () => {
      listeners.delete(l);
      if (!listeners.size) {
        clearTimeout(retry);
        stream?.close();
        stream = null;
      }
    };
  }, [key]);
}

/** A date as the panel shows how close it is: overdue, today, soon, or the date. */
export function dueOf(due: string | null, now = new Date()): { text: string; level: 'over' | 'soon' | 'later' } | null {
  if (!due || !/^\d{4}-\d{2}-\d{2}$/.test(due)) return null;
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const [y, m, d] = due.split('-').map(Number);
  const days = Math.round((new Date(y, m - 1, d).getTime() - today.getTime()) / 86400000);
  if (days < 0) return { text: `overdue ${-days}d`, level: 'over' };
  if (days === 0) return { text: 'due today', level: 'soon' };
  if (days === 1) return { text: 'due tomorrow', level: 'soon' };
  if (days <= 3) return { text: `due in ${days}d`, level: 'soon' };
  return { text: `due ${new Date(y, m - 1, d).toLocaleDateString([], { month: 'short', day: 'numeric' })}`, level: 'later' };
}

/** Who did it, as the panel says it. */
export const byWord = (by: string | null | undefined) => (by === 'you' ? 'You' : by === 'assistant' ? 'AI' : by ?? '');

/** Notes' four kinds, each a tab. */
export const NOTE_KINDS = [
  { id: 'knowledge', label: 'Knowledge', one: 'knowledge', about: 'How a system or the business works, where something is', placeholder: 'Something worth knowing…' },
  { id: 'lesson', label: 'Lessons', one: 'lesson', about: 'A mistake, and the rule it became', placeholder: 'A lesson: what went wrong, and the rule…' },
  { id: 'question', label: 'Questions', one: 'question', about: 'Open until it is answered', placeholder: 'A question still to be answered…' },
  { id: 'note', label: 'Notes', one: 'note', about: 'Records, reports, decisions', placeholder: 'Note something down…' },
] as const;
export type NoteKind = (typeof NOTE_KINDS)[number]['id'];

/** What a look back on a session may keep each item as. */
export const REVIEW_KINDS = [
  { id: 'knowledge', label: 'Knowledge' },
  { id: 'lesson', label: 'Lesson' },
  { id: 'note', label: 'Note' },
  { id: 'rule', label: 'Rule (your instructions)' },
] as const;

export interface Agent {
  id: string;
  name: string;
  description: string;
  steps: string;
  standards: string;
  skills: string[];
  topics: string[];
  tools: string[] | null;
  createdAt: string;
  updatedAt: string;
}

export interface Skill {
  id: string;
  name: string;
  description: string;
  body: string;
  createdAt: string;
  updatedAt: string;
  /** The prompt it is offered as: `/mcp__conduit__<prompt>` in Claude Code. */
  prompt: string;
}

export interface Session {
  id: string;
  /** What it is called, by what it worked on (its tasks and topic), else its project or client;
   *  numbered when several share a name. */
  name: string;
  /** What it asked or proposed that still waits in the inbox. */
  waiting: number;
  /** the user paused it: its tools refuse until resumed; other sessions go on */
  paused: boolean;
  client: string;
  token: string | null;
  agent: string | null;
  startedAt: string;
  endedAt: string | null;
  calls: number;
  bytes: number;
  /** Its last call (its start, before one). */
  lastAt: string;
  failed: number;
  rejected: number;
  /** The folder its client works in (a project), as the client said. */
  project: string | null;
  /** The topic it took up last. */
  topic: string | null;
  /** Its calls that made something, by tool (`task_add`: 2, `http_prepare`: 1, …). */
  made: Record<string, number>;
  /** The task it is on: picked (briefing with a task, continue), else last started or handed off. */
  task: { id: string; ref: string; title: string; status: Status } | null;
}


/** How long from `a` to `b`, short ("under a minute", "3 min", "1 h 20 min"). */
export function span(a: string, b: string): string {
  const min = Math.round((Date.parse(b) - Date.parse(a)) / 60_000);
  if (min < 1) return 'under a minute';
  if (min < 60) return `${min} min`;
  const h = Math.floor(min / 60);
  return min % 60 ? `${h} h ${min % 60} min` : `${h} h`;
}

/** A day as a list heads it: Today, Yesterday, or its date. */
export function dayOf(iso: string, now = new Date()): string {
  const d = new Date(iso);
  const days = Math.round((new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime() - new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()) / 86_400_000);
  if (days === 0) return 'Today';
  if (days === 1) return 'Yesterday';
  return d.toLocaleDateString([], { weekday: 'short', month: 'short', day: 'numeric', year: d.getFullYear() === now.getFullYear() ? undefined : 'numeric' });
}

/** What a session left, in words ("2 tasks · 1 note · 3 prepared"). */
export function madeWords(made: Record<string, number>): string[] {
  const n = (t: string) => made[t] ?? 0;
  const prepared = Object.entries(made)
    .filter(([t]) => t.endsWith('_prepare'))
    .reduce((a, [, c]) => a + c, 0);
  return [
    n('task_add') && plural(n('task_add'), 'task'),
    // `memory_write` before memory became Notes
    n('note_add') + n('memory_write') && plural(n('note_add') + n('memory_write'), 'note'),
    n('summary_write') && plural(n('summary_write'), 'summary', 'summaries'),
    // `inbox_ask` before questions were kept in Notes
    n('ask') + n('inbox_ask') && plural(n('ask') + n('inbox_ask'), 'question'),
    prepared && `${prepared} prepared`,
    n('session_review') && 'a look back',
  ].filter(Boolean) as string[];
}

/** An open session with no call for this long shows as idle: its client may have gone away
 *  without saying so (the connection itself closes after 8 hours idle). */
const IDLE_AFTER_MS = 30 * 60_000;
export const isIdle = (lastAt: string, now = Date.now()) => now - Date.parse(lastAt) > IDLE_AFTER_MS;

/** Now, again every minute: what depends on how long ago something was (idle) keeps up by
 *  itself, with no event to redraw it. */
export function useMinute(): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(t);
  }, []);
  return now;
}

/** A connected session as the overview lists it. */
export interface OpenSession {
  id: string;
  client: string;
  agent: string | null;
  startedAt: string;
  lastAt: string;
  calls: number;
  project: string | null;
}

export interface Call {
  id: number;
  session: string | null;
  at: string;
  tool: string;
  agent: string | null;
  ok: boolean;
  summary: string;
  args: string;
  result: string;
  ms: number;
  bytes: number;
}

export interface Summary {
  id: number;
  scope: 'global' | 'topic' | 'agent';
  name: string | null;
  body: string;
  createdBy: string;
  createdAt: string;
}

export interface ToolInfo {
  name: string;
  description: string;
  /** about how many tokens its definition takes in each session's context while it is on */
  tokens?: number;
  lastUsed: string | null;
  today: number;
}

/** A time as the panel shows it: the time today, else the date. */
export function when(iso: string | null | undefined): string {
  if (!iso) return '';
  const d = new Date(iso);
  const today = new Date();
  return d.toDateString() === today.toDateString()
    ? d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
    : d.toLocaleDateString([], { month: 'short', day: 'numeric', year: d.getFullYear() === today.getFullYear() ? undefined : 'numeric' });
}

/** A size in bytes, short. */
export function size(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

/** Open a page of the AI panel, maybe on one item: pages ask the panel through this. */
/** The client without its version ("Claude Code 2.1.283" → "Claude Code"), as the server names
 *  a session. */
export const clientName = (client: string) => client.replace(/\s+v?\d[\w.-]*$/, '') || client;

export const OPEN_AI_PAGE = 'conduit:ai-page';
/** Open an AI page, maybe on one item (`focus`) or, on Tasks, a filter (`show`: a status,
 *  `overdue` or `done_week`). */
export function openAiPage(page: string, focus?: string, show?: string) {
  window.dispatchEvent(new CustomEvent(OPEN_AI_PAGE, { detail: { page, focus, show } }));
}

/** An open task that needs a look (overdue, urgent and untouched, its handoff gone stale), and why. */
export interface Attention {
  task: Task;
  why: string;
}

/** The day `days` from today, YYYY-MM-DD (local): until when "still on it" puts a task off. */
export function daysOn(days: number, from = new Date()): string {
  const d = new Date(from.getFullYear(), from.getMonth(), from.getDate() + days);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}
