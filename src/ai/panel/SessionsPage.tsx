import { useMemo, useState } from 'react';
import { useArmedConfirm } from '../../hooks/useArmedConfirm';
import { downloadText } from '../../lib/share';
import { call, dayOf, isIdle, madeWords, size, span, useMinute, when, type Call, type Session } from './api';
import { plural } from '../../lib/text';
import { Blank, ErrorLine, useLoad } from './ui';

/** Each connection of an assistant: who, as which agent, what it did, and how it ended. */
export default function SessionsPage() {
  const { value, error } = useLoad(() => call<Session[]>('GET', '/sessions'), ['sessions', 'activity']);
  const [selected, setSelected] = useState<string | null>(null);
  const list = value ?? [];
  const current = list.find((s) => s.id === selected) ?? null;
  const minute = useMinute();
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
        <ErrorLine error={error} />
        {value && list.length === 0 ? (
          <Blank title="No sessions yet">Each conversation an assistant has through Conduit is a session: where it worked, what it did, every call, and what it left.</Blank>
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
                        <span className="grow">{title(s)}</span>
                        <State s={s} minute={minute} />
                      </span>
                      <span className="task-row-meta session-meta">
                        <span>{clientName(s.client)}</span>
                        {s.topic && <span>{s.topic}</span>}
                        {s.agent && <span>as {s.agent}</span>}
                        <span>{times(s)}</span>
                        <span>{plural(s.calls, 'call')}</span>
                        {s.failed > 0 && <span className="text-bad">{s.failed} failed</span>}
                        {s.rejected > 0 && <span className="text-warn">{s.rejected} rejected</span>}
                      </span>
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

/** A session by what it worked on: its project, else its client. */
const title = (s: Session) => s.project || clientName(s.client) || 'An assistant';

/** The client without its version ("Claude Code"). */
const clientName = (client: string) => client.replace(/\s+v?\d[\w.-]*$/, '') || client;

/** When it ran: start to end with how long, or since when. */
function times(s: Session): string {
  const at = (iso: string) => new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  return s.endedAt ? `${at(s.startedAt)} – ${at(s.endedAt)} (${span(s.startedAt, s.endedAt)})` : `since ${at(s.startedAt)}`;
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
          <button className="btn-secondary btn-sm" title="Its tools refuse from now on; its session memory goes" onClick={() => void call('POST', `/sessions/${s.id}/end`).catch((e) => setError((e as Error).message))}>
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
          {del.showsArmed('d') ? s.endedAt ? 'Click again to delete' : 'Click again: it ends, then goes' : 'Delete'}
        </button>
      </div>
      <h2 className="session-title">
        <span className="grow">{title(s)}</span>
        <State s={s} minute={minute} />
      </h2>
      <dl className="session-facts">
        <dt>Assistant</dt>
        <dd>
          {s.client || 'unknown'}
          {s.agent && <> · as the {s.agent} agent</>}
          {s.token && <> · token {s.token}</>}
        </dd>
        {s.project && (
          <>
            <dt>Worked in</dt>
            <dd>{s.project}</dd>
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
            <span className="mono faint call-at">{new Date(c.at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' })}</span>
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
