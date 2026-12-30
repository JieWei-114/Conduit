import { useMemo, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { downloadText } from '../../lib/share';
import { STATUSES, call, clientName, closed, dayOf, isIdle, madeWords, openAiPage, size, span, useMinute, when, type Call, type Session } from './api';
import { plural } from '../../lib/text';
import { PageTitle, Blank, ErrorLine, useLoad } from './ui';

type Show = 'calls' | 'working' | 'all';
const SHOW_LS = 'conduit.ai.sessions.show.v1';

/** A client opens a second connection beside the one it works in (to look at the tools) that
 *  never calls one: such a session, started within this long of one of the same client that did
 *  call, is the same conversation and not listed apart. */
const PROBE_MS = 10_000;

/** The sessions the list shows: with calls (the default; a session with none did nothing),
 *  working now, or every one but the probes beside a session that worked. */
export function shownSessions(list: Session[], show: Show, now: number): Session[] {
  if (show === 'calls') return list.filter((s) => s.calls > 0);
  if (show === 'working') return list.filter((s) => !s.endedAt && s.calls > 0 && !isIdle(s.lastAt, now));
  return list.filter(
    (s) => s.calls > 0 || !list.some((o) => o.calls > 0 && clientName(o.client) === clientName(s.client) && Math.abs(Date.parse(o.startedAt) - Date.parse(s.startedAt)) <= PROBE_MS),
  );
}

/** Each connection of an assistant: who, as which agent, what it did, and how it ended. */
export default function SessionsPage() {
  const { value, error } = useLoad(() => call<Session[]>('GET', '/sessions'), ['sessions', 'activity']);
  const [selected, setSelected] = useState<string | null>(null);
  const [show, setShowState] = useState<Show>(() => {
    try {
      const v = localStorage.getItem(SHOW_LS);
      return v === 'working' || v === 'all' ? v : 'calls';
    } catch {
      return 'calls';
    }
  });
  const setShow = (v: Show) => {
    setShowState(v);
    try {
      localStorage.setItem(SHOW_LS, v);
    } catch {
      /* kept for this visit only */
    }
  };
  const minute = useMinute();
  const all = value ?? [];
  const list = shownSessions(all, show, minute);
  const current = all.find((s) => s.id === selected) ?? null;
  // by the day each started, newest first (the server lists the open ones first)
  const days = useMemo(() => {
    const by = new Map<string, Session[]>();
    for (const s of [...list].sort((x, y) => y.startedAt.localeCompare(x.startedAt))) {
      const d = dayOf(s.startedAt);
      by.set(d, [...(by.get(d) ?? []), s]);
    }
    return [...by.entries()];
  }, [list]);
  return (
    <div className={`split ${selected ? 'split-has-detail' : ''}`}>
      <div className="split-list">
        <PageTitle>Sessions</PageTitle>
        <ErrorLine error={error} />
        {all.length > 0 && (
          <div className="tasks-bar">
            <select aria-label="Show sessions" value={show} onChange={(e) => setShow(e.target.value as Show)}>
              <option value="calls">With calls ({shownSessions(all, 'calls', minute).length})</option>
              <option value="working">Working now ({shownSessions(all, 'working', minute).length})</option>
              <option value="all">Every session ({shownSessions(all, 'all', minute).length})</option>
            </select>
          </div>
        )}
        {value && all.length === 0 ? (
          <Blank title="No sessions yet">Each conversation an assistant has through Conduit is a session: where it worked, what it did, every call, and what it left.</Blank>
        ) : value && list.length === 0 ? (
          <Blank title={show === 'working' ? 'No session is working now' : 'No session made a call'}>{show === 'working' ? 'One shows here while its assistant calls Conduit.' : 'A connection that made no call is left out: show every session to see it.'}</Blank>
        ) : (
          days.map(([day, sessions]) => (
            <section key={day} className="tasks-group" aria-label={day}>
              <div className="tasks-group-head">
                <span>{day}</span>
                <span>{sessions.length}</span>
              </div>
              <ul className="tasks-rows">
                {sessions.map((s) => (
                  <li key={s.id} className={`task-row ${s.id === selected ? 'active' : ''}`}>
                    <button type="button" className="task-row-main" aria-current={s.id === selected || undefined} onClick={() => setSelected(s.id)}>
                      <span className="task-row-title session-row-title">
                        <span className="grow">{s.name}</span>
                        <State s={s} minute={minute} />
                      </span>
                      <span className="task-row-meta session-meta">
                        {subtitle(s) && <span>{subtitle(s)}</span>}
                        {s.agent && <span>as {s.agent}</span>}
                        <span>{times(s)}</span>
                        <span>{plural(s.calls, 'call')}</span>
                        {s.failed > 0 && <span className="text-bad">{s.failed} failed</span>}
                        {s.rejected > 0 && <span className="text-warn">{s.rejected} rejected</span>}
                      </span>
                      {s.task && (
                        <span className="task-row-meta session-on" title={`The task it is on: ${s.task.ref} ${s.task.title}`}>
                          On {s.task.ref} {s.task.title}
                        </span>
                      )}
                      {madeWords(s.made).length > 0 && <span className="task-row-meta session-made">Left {madeWords(s.made).join(' · ')}</span>}
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          ))
        )}
      </div>
      <div className="split-detail">{current ? <SessionDetail key={current.id} s={current} minute={minute} onBack={() => setSelected(null)} /> : <Blank title="Pick a session">Where it worked, what it did and left, and every call in order open here.</Blank>}</div>
    </div>
  );
}

/** Where it worked and with what, beside its name: its project and client (without the
 *  version), each left out where the name already says it. */
const subtitle = (s: Session) =>
  [s.project, clientName(s.client)]
    .filter((x): x is string => !!x && !s.name.toLowerCase().startsWith(x.toLowerCase()))
    .join(' · ');

/** When it ran: from its start to its last call, with how long it was at work. One ended long
 *  after its last call (closed when Conduit next started, or after hours idle) says when it
 *  ended apart, so the hours it sat idle do not read as work. */
export function times(s: Pick<Session, 'startedAt' | 'endedAt' | 'lastAt' | 'calls'>): string {
  const at = (iso: string) => new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  if (!s.endedAt) return s.calls > 0 ? `since ${at(s.startedAt)} · last call ${when(s.lastAt)}` : `since ${at(s.startedAt)}`;
  if (s.calls === 0) return `${at(s.startedAt)}, no call`;
  const worked = `${at(s.startedAt)} – ${at(s.lastAt)} (${span(s.startedAt, s.lastAt)})`;
  return Date.parse(s.endedAt) - Date.parse(s.lastAt) > 30 * 60_000 ? `${worked} · ended ${dayOf(s.endedAt).toLowerCase() === 'today' ? '' : `${dayOf(s.endedAt)} `}${at(s.endedAt)}` : worked;
}

/** Working now, idle, or ended. */
function State({ s, minute }: { s: Session; minute: number }) {
  if (s.endedAt) return <span className="session-state faint">ended</span>;
  if (s.paused)
    return (
      <span className="session-state text-warn" title="Its tools refuse until you resume it; other sessions go on">
        paused
      </span>
    );
  return isIdle(s.lastAt, minute) ? (
    <span className="session-state faint" title={`No call since ${when(s.lastAt)}: its client may have gone`}>
      <span className="live-dot idle" aria-hidden /> idle
    </span>
  ) : (
    <span className="session-state text-ok">
      <span className="live-dot" aria-hidden /> working
    </span>
  );
}

function SessionDetail({ s, minute, onBack }: { s: Session; minute: number; onBack: () => void }) {
  const calls = useLoad(() => call<Call[]>('GET', `/sessions/calls?session=${s.id}`), ['activity'], [s.id]);
  const [error, setError] = useState('');
  const del = useArmedConfirm();
  return (
    <div className="task-detail">
      <div className="task-detail-top">
        <button type="button" className="btn-ghost btn-sm task-back" onClick={onBack}>
          ← Sessions
        </button>
        <span className="grow" />
        {!s.endedAt && (
          <button
            className="btn-secondary btn-sm"
            title={s.paused ? 'Its tools work again' : 'Its tools refuse until you resume it; other sessions go on'}
            onClick={() => void call('POST', `/sessions/${s.id}/pause`, { paused: !s.paused }).catch((e) => setError((e as Error).message))}
          >
            {s.paused ? 'Resume' : 'Pause'}
          </button>
        )}
        {!s.endedAt && (
          <button className="btn-secondary btn-sm" title="Its tools refuse from now on; its assistant starts a new session to go on" onClick={() => void call('POST', `/sessions/${s.id}/end`).catch((e) => setError((e as Error).message))}>
            End session
          </button>
        )}
        <button
          className="btn-ghost btn-sm"
          onClick={async () => {
            try {
              downloadText('ai', 'session', 'md', await call<string>('GET', `/sessions/${s.id}/export`), 'text/markdown');
            } catch (e) {
              setError((e as Error).message);
            }
          }}
        >
          Export
        </button>
        <button
          className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`}
          onBlur={del.disarm}
          onClick={async () => {
            if (!del.isArmed('d')) return del.arm('d');
            try {
              await call('DELETE', `/sessions/${s.id}`);
              onBack();
            } catch (e) {
              setError((e as Error).message);
            }
          }}
        >
          {del.showsArmed('d') ? confirmLabel(s.endedAt ? 'delete it' : 'end and delete it') : 'Delete'}
        </button>
      </div>
      {del.showsArmed('d') && (
        <div className="status warn" role="status">
          <span>
            Deletes its {plural(s.calls, 'call')} from Activity.
            {s.waiting > 0 && ` ${plural(s.waiting, 'question or proposal', 'questions or proposals')} it made still ${s.waiting === 1 ? 'waits' : 'wait'} in the inbox: you can still answer, but no assistant can read the answer once it is deleted.`}
          </span>
        </div>
      )}
      <h2 className="session-title">
        <span className="grow">{s.name}</span>
        <State s={s} minute={minute} />
      </h2>
      <dl className="session-facts">
        <dt>Assistant</dt>
        <dd>
          {/* the version said as one, so "Claude Code 1" is not read as a session's number */}
          {s.client ? (clientName(s.client) === s.client ? s.client : `${clientName(s.client)} (version ${s.client.slice(clientName(s.client).length).trim().replace(/^v/, '')})`) : 'unknown'}
          {s.agent && <> · as the {s.agent} agent</>}
          {s.token && <> · token {s.token}</>}
        </dd>
        {s.project && (
          <>
            <dt>Worked in</dt>
            <dd>{s.project}</dd>
          </>
        )}
        {s.task && (
          <>
            <dt>On task</dt>
            <dd>
              {/* opens it in Tasks, where its handoff log says where this session left it */}
              <button type="button" className="btn-link" title="Open it in Tasks" onClick={() => openAiPage('tasks', s.task!.id)}>
                {s.task.ref} {s.task.title}
              </button>
              {closed(s.task.status) && <span className="faint"> · {STATUSES.find((x) => x.id === s.task!.status)?.label.toLowerCase()}</span>}
            </dd>
          </>
        )}
        {s.topic && (
          <>
            <dt>Topic</dt>
            <dd>{s.topic}</dd>
          </>
        )}
        <dt>When</dt>
        <dd>
          {dayOf(s.startedAt)}, {times(s)}
        </dd>
        <dt>Did</dt>
        <dd>
          {plural(s.calls, 'call')}
          {s.failed > 0 && <span className="text-bad"> · {s.failed} failed</span>}
          {s.rejected > 0 && <span className="text-warn"> · {s.rejected} rejected by you</span>}
          {' · '}
          {size(s.bytes)} read by the assistant
        </dd>
        {madeWords(s.made).length > 0 && (
          <>
            <dt>Left</dt>
            <dd>{madeWords(s.made).join(' · ')}</dd>
          </>
        )}
      </dl>
      <ErrorLine error={error || calls.error} />
      <CallList calls={[...(calls.value ?? [])].reverse()} />
    </div>
  );
}

/** Calls as a timeline: each opens to what was sent and what came back (masked as the assistant
 *  saw it). */
export function CallList({ calls, onDelete }: { calls: Call[]; onDelete?: (id: number) => void }) {
  const [open, setOpen] = useState<number | null>(null);
  if (!calls.length) return <div className="hint">No calls.</div>;
  return (
    <ol className="call-list">
      {calls.map((c) => (
        <li key={c.id} className={c.ok ? '' : 'call-failed'}>
          <button type="button" className="call-row" aria-expanded={open === c.id} onClick={() => setOpen(open === c.id ? null : c.id)}>
            <span className="mono faint call-at" title={new Date(c.at).toLocaleString()}>
              {new Date(c.at).toDateString() !== new Date().toDateString() && `${new Date(c.at).toLocaleDateString([], { month: 'short', day: 'numeric' })} `}
              {new Date(c.at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' })}
            </span>
            <span className="mono call-tool">{c.tool}</span>
            <span className={`call-summary ${c.ok ? '' : 'text-bad'}`}>{c.summary}</span>
            <span className="faint call-cost">
              {c.ms} ms · {size(c.bytes)}
            </span>
          </button>
          {open === c.id && (
            <div className="call-detail">
              <div className="faint">Sent</div>
              <pre className="cmd-preview break">{pretty(c.args)}</pre>
              <div className="faint">Answered{c.agent ? ` (as ${c.agent})` : ''}</div>
              <pre className="cmd-preview break">{pretty(c.result) || '(nothing)'}</pre>
              {onDelete && (
                <button className="btn-ghost btn-sm btn-danger" onClick={() => onDelete(c.id)}>
                  Delete this call
                </button>
              )}
            </div>
          )}
        </li>
      ))}
    </ol>
  );
}

function pretty(s: string): string {
  try {
    return JSON.stringify(JSON.parse(s), null, 2);
  } catch {
    return s;
  }
}
