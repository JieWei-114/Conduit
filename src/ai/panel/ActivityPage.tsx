import { useMemo, useState } from 'react';
import { call, type Call, type Session, type ToolInfo, type Topic } from './api';
import { CallList } from './SessionsPage';
import { PageTitle, ErrorLine, useLoad } from './ui';

/** Every call of every session on one timeline, filtered; older ones a page at a time. */
export default function ActivityPage() {
  const [session, setSession] = useState('');
  const [tool, setTool] = useState('');
  const [agent, setAgent] = useState('');
  const [outcome, setOutcome] = useState('');
  const [topic, setTopic] = useState('');
  // how far back the timeline is open: the newest page at first; "Older calls" takes it back a
  // page, and from then on every call from there on is read, so new calls add to it and none
  // falls out of view between two pages
  const [floor, setFloor] = useState<number | null>(null);
  const [end, setEnd] = useState(false);
  const qs = new URLSearchParams({ session, tool, agent, outcome, topic });
  const latest = useLoad(() => call<Call[]>('GET', `/sessions/calls?${qs}${floor != null ? `&since=${floor}` : ''}`), ['activity'], [session, tool, agent, outcome, topic, floor]);
  // newest first, by the name the Sessions page gives each; one that made no call has none to show
  const sessions = [...(useLoad(() => call<Session[]>('GET', '/sessions'), ['sessions']).value ?? [])].filter((s) => s.calls > 0).sort((a, b) => b.startedAt.localeCompare(a.startedAt));
  const topics = useLoad(() => call<Topic[]>('GET', '/tasks/topics'), ['topics']).value ?? [];
  const tools =
    useLoad(
      () =>
        fetch('/api/mcp/tools')
          .then((r) => r.json())
          .then((d) => d.tools as ToolInfo[]),
      [],
    ).value ?? [];
  const agents = useMemo(() => [...new Set(sessions.map((s) => s.agent).filter(Boolean) as string[])], [sessions]);
  const all = latest.value ?? [];
  // more before it: a first page that is full, or an older page that was
  const hasMore = !end && (floor != null || all.length >= 200);
  const more = async () => {
    const last = all[all.length - 1];
    if (!last) return;
    try {
      const page = await call<Call[]>('GET', `/sessions/calls?${qs}&before=${last.id}`);
      if (page.length < 200) setEnd(true);
      if (page.length) setFloor(page[page.length - 1].id);
    } catch (e) {
      latest.setError((e as Error).message);
    }
  };
  const filter = (set: (v: string) => void) => (e: { target: { value: string } }) => {
    setFloor(null);
    setEnd(false);
    set(e.target.value);
  };
  return (
    <div className="ai-page">
      <div className="ai-page-head">
        <div>
          <PageTitle>Activity</PageTitle>
          <div className="hint m-0">Every call the AI assistant made, newest first: what it sent, and what it was given back (as masked as it saw it).</div>
        </div>
      </div>
      <div className="activity-filters">
        <select aria-label="Session" value={session} onChange={filter(setSession)}>
          <option value="">Every session</option>
          {sessions.map((s) => (
            <option key={s.id} value={s.id}>
              {s.name} · {new Date(s.startedAt).toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })}
            </option>
          ))}
        </select>
        <select aria-label="Tool" value={tool} onChange={filter(setTool)}>
          <option value="">Every tool</option>
          {tools.map((t) => (
            <option key={t.name} value={t.name}>
              {t.name}
            </option>
          ))}
        </select>
        {agents.length > 0 && (
          <select aria-label="Agent" value={agent} onChange={filter(setAgent)}>
            <option value="">Every agent</option>
            {agents.map((a) => (
              <option key={a} value={a}>
                {a}
              </option>
            ))}
          </select>
        )}
        {topics.length > 0 && (
          <select aria-label="Topic" value={topic} onChange={filter(setTopic)}>
            <option value="">Every topic</option>
            {topics.map((t) => (
              <option key={t.name} value={t.name}>
                {t.name}
              </option>
            ))}
          </select>
        )}
        <select aria-label="Outcome" value={outcome} onChange={filter(setOutcome)}>
          <option value="">Done or failed</option>
          <option value="ok">Done</option>
          <option value="failed">Failed or refused</option>
        </select>
      </div>
      <ErrorLine error={latest.error} />
      <CallList calls={all} onDelete={(id) => void call('DELETE', `/sessions/calls/${id}`).then(() => latest.reload()).catch((e) => latest.setError((e as Error).message))} />
      {hasMore && (
        <button className="btn-ghost btn-sm" onClick={() => void more()}>
          Older calls
        </button>
      )}
    </div>
  );
}
