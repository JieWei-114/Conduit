import { NavTop } from '../../components/Fold';
import { useFold } from '../../lib/folds';
import { useEffect, useState } from 'react';
import OverviewPage from './OverviewPage';
import TasksPage from './TasksPage';
import NotesPage from './NotesPage';
import SourcesPage from './SourcesPage';
import WebPage from './WebPage';
import CodePage from './CodePage';
import MediaPage from './MediaPage';
import RecycleBinPage from './RecycleBinPage';
import InboxPage from './InboxPage';
import AgentsPage, { Skills } from './AgentsPage';
import RulesPage from './RulesPage';
import SessionsPage from './SessionsPage';
import ActivityPage from './ActivityPage';
import ConnectPage from './ConnectPage';
import ClaudePage from './ClaudePage';
import { OPEN_AI_PAGE, call } from './api';
import { useLoad } from './ui';
import { Here, Icon, toneOf } from '../../components/Icon';

type Page = 'overview' | 'inbox' | 'tasks' | 'notes' | 'sources' | 'web' | 'code' | 'media' | 'bin' | 'skills' | 'agents' | 'rules' | 'claude' | 'sessions' | 'activity' | 'connect';
/** The pages by what they are for: what to do now, what is kept to look things up in, how the
 *  assistant is set up, and what it did (with what was deleted). */
export const AI_PAGES: { id: Page; label: string; title: string; group: string }[] = [
  { id: 'overview', label: 'Overview', title: 'Where things stand, and summaries of recent work', group: 'Work' },
  { id: 'inbox', label: 'Inbox', title: 'What the assistant asks you, and what waits for your yes', group: 'Work' },
  { id: 'tasks', label: 'Tasks', title: 'Work by topic: status, priority, due date, steps, sub-tasks, and how it was solved', group: 'Work' },
  { id: 'notes', label: 'Notes', title: 'Knowledge, lessons, questions and notes, by topic', group: 'Library' },
  { id: 'sources', label: 'Sources', title: 'Your files and the web pages you kept: read on this Mac, and answered from in Ask, with the page', group: 'Library' },
  { id: 'web', label: 'Web', title: 'Search and read the web, keep a site, and see what your assistants looked up', group: 'Library' },
  { id: 'code', label: 'Code', title: 'A map of your code: find a function by name or by what it does, and what uses it', group: 'Library' },
  { id: 'media', label: 'Pictures', title: 'Pictures and video, made by OpenAI or Google with your own key: the price is shown first', group: 'Library' },
  { id: 'rules', label: 'Rules', title: 'Your instructions, pause, tools, what it may read and change, tokens', group: 'How it works' },
  { id: 'skills', label: 'Skills', title: 'Procedures for a kind of work, followed by every session and called as prompts', group: 'How it works' },
  { id: 'agents', label: 'Agents', title: 'Specialists you name, with their steps, standards and skills', group: 'How it works' },
  { id: 'claude', label: 'MCP & plugins', title: "Claude Code's MCP servers and plugins: where each comes from, on or off and why, whether it answers", group: 'How it works' },
  { id: 'connect', label: 'Connect', title: 'How to connect an AI assistant to Conduit', group: 'How it works' },
  { id: 'sessions', label: 'Sessions', title: 'Each connection of an assistant, and what it did', group: 'History' },
  { id: 'activity', label: 'Activity', title: 'Every call the assistant made', group: 'History' },
  { id: 'bin', label: 'Recycle bin', title: 'Notes and tasks deleted in the last 30 days, each with why it went: restore one with its number', group: 'History' },
];
const LS = 'conduit.ai.page.v1';
const HERE = Object.fromEntries(AI_PAGES.map((p) => [p.id, { icon: p.id, tone: toneOf(p.group) }]));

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
  // counted, so the item closed a moment ago opens again when it is asked for again
  const [asked, setAsked] = useState(0);
  // a filter to open Tasks on (an overview card's), new each time so the same card works twice
  const [show, setShow] = useState<{ show: string; n: number } | null>(null);
  const go = (p: Page, f: string | null = null, sh: string | null = null) => {
    setPage(p);
    setFocus(f);
    setAsked((n) => n + 1);
    setShow(sh ? { show: sh, n: Date.now() } : null);
    try {
      localStorage.setItem(LS, p);
    } catch {
      /* kept for this visit only */
    }
  };
  // another page, or another panel, opens a page here (and maybe one item on it)
  useEffect(() => {
    const on = (e: Event) => {
      const { page: p, focus: f, show: sh } = (e as CustomEvent).detail ?? {};
      if (AI_PAGES.some((x) => x.id === p)) go(p, f ?? null, sh ?? null);
    };
    window.addEventListener(OPEN_AI_PAGE, on);
    return () => window.removeEventListener(OPEN_AI_PAGE, on);
  }, []);
  const [fold] = useFold('ai.nav');
  const waiting = useLoad(() => call<{ inbox: number; blocking: number; paused: boolean; openQuestions: number }>('GET', '/overview/status'), ['inbox', 'rules', 'notes']).value;

  return (
    <div className={`navlay ai-panel ${fold ? 'nav-folded' : ''}`}>
      <nav className="navlist" aria-label="AI panel">
        <NavTop title="AI assistant" fold="ai.nav" />
        {AI_PAGES.map((p, i) => [
          i === 0 || AI_PAGES[i - 1].group !== p.group ? (
            <div key={`g-${p.group}`} className="navlist-label">
              {p.group}
            </div>
          ) : null,
          <button type="button" key={p.id} className={`navitem ${page === p.id ? 'active' : ''}`} aria-pressed={page === p.id} title={fold ? `${p.label}: ${p.title}` : p.title} onClick={() => go(p.id)}>
            <Icon name={p.id} tone={toneOf(p.group)} />
            <span className="nav-name">{p.label}</span>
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
              <span className="nav-count nav-count-bad nav-paused" title="The assistant is paused">
                paused
              </span>
            )}
          </button>,
        ])}
      </nav>
      {/* a phone: the pages as one menu, grouped and counted as above, rather than a row that
          scrolls sideways out of sight */}
      <select className="ai-nav-select" aria-label="AI page" value={page} onChange={(e) => go(e.target.value as Page)}>
        {[...new Set(AI_PAGES.map((p) => p.group))].map((g) => (
          <optgroup key={g} label={g}>
            {AI_PAGES.filter((p) => p.group === g).map((p) => (
              <option key={p.id} value={p.id}>
                {p.label}
                {p.id === 'inbox' && !!waiting?.inbox ? ` (${waiting.inbox} waiting${waiting.blocking ? ', blocking' : ''})` : ''}
                {p.id === 'notes' && !!waiting?.openQuestions ? ` (${waiting.openQuestions} open questions)` : ''}
                {p.id === 'rules' && waiting?.paused ? ' (paused)' : ''}
              </option>
            ))}
          </optgroup>
        ))}
      </select>
      <div className={`navcontent ${['tasks', 'notes', 'sources', 'skills', 'agents', 'sessions'].includes(page) ? 'navcontent-wide' : ''}`}>
        <Here.Provider value={HERE[page]}>
        <div className="navcontent-inner">
          {page === 'overview' && <OverviewPage />}
          {page === 'tasks' && <TasksPage focus={focus} asked={asked} show={show} />}
          {page === 'inbox' && <InboxPage />}
          {page === 'notes' && <NotesPage focus={focus} asked={asked} />}
          {page === 'sources' && <SourcesPage focus={focus} asked={asked} />}
          {page === 'web' && <WebPage focus={focus} />}
          {page === 'code' && <CodePage />}
          {page === 'media' && <MediaPage />}
          {page === 'bin' && <RecycleBinPage />}
          {page === 'skills' && <Skills focus={focus} asked={asked} />}
          {page === 'agents' && <AgentsPage focus={focus} asked={asked} />}
          {page === 'rules' && <RulesPage />}
          {page === 'claude' && <ClaudePage />}
          {page === 'sessions' && <SessionsPage />}
          {page === 'activity' && <ActivityPage />}
          {page === 'connect' && <ConnectPage />}
        </div>
        </Here.Provider>
      </div>
    </div>
  );
}
