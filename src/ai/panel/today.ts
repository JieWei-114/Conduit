// What to do first: everything that asks for the user, from the tasks, the inbox, the pipelines
// and other apps, as one list in order, each with why it stands there. Nothing is guessed: the
// order is the one written in `RANK`, and within it the oldest or most urgent first.

import type { Attention } from './api';

/** Something waiting in another app, and the app that said so. */
export interface Waits {
  app: string;
  name: string;
  items: { id: string; title: string; about: string; at: number }[];
}

export interface CiSeen {
  source: string;
  at: string;
  problem: string | null;
  heads: { name: string; red: boolean; task: string | null; /** its task was closed: the user knows */ known?: boolean; url: string | null; at: string | null }[];
  issues: { number: number; title: string; url: string; at: string }[];
}

export interface TodayTask {
  id: string;
  ref: string;
  title: string;
  extra: string | null;
  topic: string | null;
  next?: string | null;
}

export interface TodayInput {
  inbox: number;
  blocking: number;
  waits: Waits[];
  ci: CiSeen[];
  looks: Attention[];
  overdue: TodayTask[];
  dueSoon: TodayTask[];
  inProgress: TodayTask[];
  /** Today as YYYY-MM-DD. */
  day: string;
}

export type Go = { to: 'inbox' } | { to: 'task'; id: string } | { to: 'app'; app: string; name: string } | { to: 'url'; url: string } | { to: 'panel'; panel: string };

export interface Row {
  key: string;
  /** T12 for a task. */
  ref?: string;
  title: string;
  why: string;
  tone?: 'bad' | 'warn';
  go: Go;
  /** A task that has waited a while: it can be put off. */
  look?: boolean;
}

/** First what somebody stands still for, then what is broken, then what is late, then the rest. */
const RANK = ['blocking', 'app', 'red', 'late', 'urgent', 'today', 'look', 'inbox', 'soon', 'unread', 'next', 'issue'] as const;

/** Issues are many and seldom for today: the latest of each project only. */
const ISSUES_EACH = 2;

const many = (n: number, one: string, more = `${one}s`) => `${n} ${n === 1 ? one : more}`;

export function today(i: TodayInput): Row[] {
  const found: (Row & { rank: (typeof RANK)[number] })[] = [];
  const seen = new Set<string>();
  const add = (rank: (typeof RANK)[number], row: Row) => {
    // a task is there once, for the first reason it has
    if (seen.has(row.key)) return;
    seen.add(row.key);
    found.push({ ...row, rank });
  };
  const task = (rank: (typeof RANK)[number], t: Pick<TodayTask, 'id' | 'ref' | 'title'>, why: string, rest: Partial<Row> = {}) =>
    add(rank, { key: t.id, ref: t.ref, title: t.title, why, go: { to: 'task', id: t.id }, ...rest });

  if (i.blocking) add('blocking', { key: 'blocking', title: `Answer ${many(i.blocking, 'question')} in the inbox`, why: 'An assistant cannot go on without it', tone: 'bad', go: { to: 'inbox' } });
  for (const w of i.waits) for (const x of w.items) add('app', { key: `${w.app} ${x.id}`, title: x.title, why: [`Stands still in ${w.name}`, x.about].filter(Boolean).join(' · '), tone: 'warn', go: { to: 'app', app: w.app, name: w.name } });
  const titled = new Map([...i.looks.map((l) => l.task), ...i.overdue, ...i.dueSoon, ...i.inProgress].map((t) => [t.id, t]));
  for (const c of i.ci) {
    for (const h of c.heads.filter((x) => x.red && !x.known)) {
      // its own task tells why; one the user closed says they know
      const t = h.task ? titled.get(h.task) : undefined;
      const row = { title: `CI is red: ${h.name}`, why: `${c.source}: nothing should be released from here`, tone: 'bad' as const };
      if (h.task) add('red', { ...row, key: h.task, ref: t?.ref, go: { to: 'task', id: h.task } });
      else if (h.url) add('red', { ...row, key: h.url, go: { to: 'url', url: h.url } });
    }
    if (c.problem) add('unread', { key: `ci ${c.source}`, title: `${c.source}: its pipelines cannot be read`, why: c.problem, tone: 'warn', go: { to: 'panel', panel: 'deploy' } });
  }
  for (const { task: t, why } of i.looks) {
    const rank = why.startsWith('overdue') ? 'late' : why.startsWith('urgent') ? 'urgent' : 'look';
    task(rank, t, why, { look: true, tone: rank === 'look' ? undefined : rank === 'late' ? 'bad' : 'warn' });
  }
  for (const t of i.overdue) task('late', t, `overdue since ${t.extra}`, { tone: 'bad', look: true });
  for (const t of i.dueSoon) {
    if (t.extra === i.day) task('today', t, 'due today', { tone: 'warn' });
    else task('soon', t, `due ${t.extra}`);
  }
  const rest = i.inbox - i.blocking;
  if (rest > 0) add('inbox', { key: 'inbox', title: `Decide on ${many(rest, 'proposal or question', 'proposals and questions')} in the inbox`, why: 'What the assistant may not do without your yes', go: { to: 'inbox' } });
  // where work goes on, when it says how
  for (const t of i.inProgress) if (t.next) task('next', t, `Next: ${t.next}`);
  for (const c of i.ci) for (const x of c.issues.slice(0, ISSUES_EACH)) add('issue', { key: x.url, title: `#${x.number} ${x.title}`, why: `Open issue in ${c.source}`, go: { to: 'url', url: x.url } });

  // stable: within a rank, as it was given (the server sorts by age and priority)
  return found.sort((a, b) => RANK.indexOf(a.rank) - RANK.indexOf(b.rank)).map(({ rank: _, ...row }) => row);
}
