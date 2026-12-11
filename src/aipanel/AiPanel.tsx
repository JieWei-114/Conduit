import { useEffect, useState } from 'react';
import OverviewPage from './OverviewPage';
import TasksPage from './TasksPage';
import NotesPage from './NotesPage';
import InboxPage from './InboxPage';
import AgentsPage, { Skills } from './AgentsPage';
import RulesPage from './RulesPage';
import SessionsPage from './SessionsPage';
import ActivityPage from './ActivityPage';
import ConnectPage from './ConnectPage';
import { OPEN_AI_PAGE, call } from './api';
import { useLoad } from './ui';

type Page = 'overview' | 'inbox' | 'tasks' | 'notes' | 'skills' | 'agents' | 'rules' | 'sessions' | 'activity' | 'connect';
/** The pages in the order they are used: the work, how the assistant works, what it did. */
export const AI_PAGES: { id: Page; label: string; title: string; group: string }[] = [
  { id: 'overview', label: 'Overview', title: 'Where things stand, and summaries of recent work', group: 'Work' },
  { id: 'inbox', label: 'Inbox', title: 'What the assistant asks you, and what waits for your yes', group: 'Work' },
  { id: 'tasks', label: 'Tasks', title: 'Work by topic: status, priority, due date, steps, sub-tasks, and how it was solved', group: 'Work' },
  { id: 'notes', label: 'Notes', title: 'Knowledge, lessons, questions and notes, by topic', group: 'Work' },
  { id: 'skills', label: 'Skills', title: 'Procedures for a kind of work, followed by every session and called as prompts', group: 'How it works' },
  { id: 'agents', label: 'Agents', title: 'Specialists you name, with their steps, standards and skills', group: 'How it works' },
  { id: 'rules', label: 'Rules', title: 'Your instructions, pause, tools, what it may read and change, tokens', group: 'How it works' },
  { id: 'sessions', label: 'Sessions', title: 'Each connection of an assistant, and what it did', group: 'What it did' },
  { id: 'activity', label: 'Activity', title: 'Every call the assistant made', group: 'What it did' },
  { id: 'connect', label: 'Connect', title: 'How to connect an AI assistant to Conduit', group: 'What it did' },
];
const LS = 'conduit.ai.page.v1';

/** The AI panel: what the assistant works on, knows and did, and how to steer it. */
export default function AiPanel() {
  const [page, setPage] = useState<Page>(() => {
    try {
      const p = localStorage.getItem(LS) as Page | null;
      return p && AI_PAGES.some((x) => x.id === p) ? p : 'overview';
    } catch {
      return 'overview';
    }
  });
  const [focus, setFocus] = useState<string | null>(null);
  const go = (p: Page, f: string | null = null) => {
    setPage(p);
    setFocus(f);
    try {
      localStorage.setItem(LS, p);
    } catch {
      /* kept for this visit only */
    }
  };
  // another page, or another panel, opens a page here (and maybe one item on it)
  useEffect(() => {
    const on = (e: Event) => {
      const { page: p, focus: f } = (e as CustomEvent).detail ?? {};
      if (AI_PAGES.some((x) => x.id === p)) go(p, f ?? null);
    };
    window.addEventListener(OPEN_AI_PAGE, on);
    return () => window.removeEventListener(OPEN_AI_PAGE, on);
  }, []);
  const waiting = useLoad(() => call<{ inbox: number; blocking: number; paused: boolean; openQuestions: number }>('GET', '/overview/status'), ['inbox', 'rules', 'notes']).value;

  return (
    <div className="navlay ai-panel">
      <nav className="navlist" aria-label="AI panel">
        {AI_PAGES.map((p, i) => [
          i === 0 || AI_PAGES[i - 1].group !== p.group ? (
            <div key={`g-${p.group}`} className="navlist-label">
              {p.group}
            </div>
          ) : null,
          <button type="button" key={p.id} className={`navitem ${page === p.id ? 'active' : ''}`} aria-pressed={page === p.id} title={p.title} onClick={() => go(p.id)}>
            {p.label}
            {p.id === 'inbox' && !!waiting?.inbox && (
              <span className={`nav-count ${waiting.blocking ? 'nav-count-bad' : ''}`} aria-label={`${waiting.inbox} waiting`}>
                {waiting.inbox}
              </span>
            )}
            {p.id === 'notes' && !!waiting?.openQuestions && (
              <span className="nav-count nav-count-quiet" aria-label={`${waiting.openQuestions} open questions`} title="Questions still to be answered">
                {waiting.openQuestions}
              </span>
            )}
            {p.id === 'rules' && waiting?.paused && (
              <span className="nav-count nav-count-bad" title="The assistant is paused">
                paused
              </span>
            )}
          </button>,
        ])}
      </nav>
      <div className={`navcontent ${['tasks', 'notes', 'skills', 'agents', 'sessions'].includes(page) ? 'navcontent-wide' : ''}`}>
        <div className="navcontent-inner">
          {page === 'overview' && <OverviewPage />}
          {page === 'tasks' && <TasksPage focus={focus} />}
          {page === 'inbox' && <InboxPage />}
          {page === 'notes' && <NotesPage focus={focus} />}
          {page === 'skills' && <Skills focus={focus} />}
          {page === 'agents' && <AgentsPage />}
          {page === 'rules' && <RulesPage />}
          {page === 'sessions' && <SessionsPage />}
          {page === 'activity' && <ActivityPage />}
          {page === 'connect' && <ConnectPage />}
        </div>
      </div>
    </div>
  );
}
