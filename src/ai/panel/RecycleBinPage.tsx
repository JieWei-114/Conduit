import { useState } from 'react';
import { call, NOTE_KINDS, openAiPage, STATUSES, when, type Binned } from './api';
import { PageTitle, Blank, ErrorLine, Markdown, useLoad } from './ui';

const DAY = 86_400_000;

/** What a binned item is, as the panel names it: a note's kind, or Task. */
function kindLabel(b: Binned): string {
  if (b.kind === 'task') return 'Task';
  const k = NOTE_KINDS.find((x) => x.id === b.of);
  return k ? k.one.charAt(0).toUpperCase() + k.one.slice(1) : 'Note';
}

/** How long until it is purged, in days ("today" on its last day). */
function purgeWords(purgeAt: string, now = Date.now()): string {
  const days = Math.ceil((Date.parse(purgeAt) - now) / DAY);
  return days <= 1 ? 'purged within a day' : `purged in ${days} days`;
}

/** Notes and tasks deleted by the user, or by a proposal they approved: kept 30 days, restorable
 *  with their numbers, then purged. */
export default function RecycleBinPage() {
  const bin = useLoad(() => call<Binned[]>('GET', '/bin'), ['bin', 'notes', 'tasks']);
  const [show, setShow] = useState<'' | 'note' | 'task'>('');
  const [busy, setBusy] = useState<string | null>(null);
  const [back, setBack] = useState<{ ref: string; kind: string; id: string } | null>(null);
  const all = bin.value ?? [];
  const list = show ? all.filter((b) => b.kind === show) : all;
  const restore = async (b: Binned) => {
    setBusy(b.id);
    try {
      setBack(await call<{ ref: string; kind: string; id: string }>('POST', `/bin/${b.id}/restore`));
      bin.reload();
    } catch (e) {
      bin.setError((e as Error).message);
    } finally {
      setBusy(null);
    }
  };
  return (
    <div className="ai-page">
      <div className="ai-page-head">
        <div>
          <PageTitle>Recycle bin</PageTitle>
          <div className="hint m-0">Notes and tasks deleted in the last 30 days, each with why it went. Restore puts one back with its number.</div>
        </div>
        {all.length > 0 && (
          <div className="seg seg-sm" role="group" aria-label="Show">
            {(
              [
                ['', 'All', all.length],
                ['note', 'Notes', all.filter((b) => b.kind === 'note').length],
                ['task', 'Tasks', all.filter((b) => b.kind === 'task').length],
              ] as const
            ).map(([id, label, n]) => (
              <button key={id} type="button" className={show === id ? 'on' : ''} aria-pressed={show === id} onClick={() => setShow(id)}>
                {label} {n}
              </button>
            ))}
          </div>
        )}
      </div>
      <ErrorLine error={bin.error} />
      {back && (
        <div className="status ok bin-back" role="status">
          <span className="grow">
            {back.ref} is back in {back.kind === 'note' ? 'Notes' : 'Tasks'}.
          </span>
          <button type="button" className="btn-ghost btn-sm" onClick={() => openAiPage(back.kind === 'note' ? 'notes' : 'tasks', back.id)}>
            Open {back.ref}
          </button>
        </div>
      )}
      {bin.value && list.length === 0 ? (
        <Blank title={show ? `No ${show === 'note' ? 'notes' : 'tasks'} in the recycle bin` : 'The recycle bin is empty'}>
          What you delete in Notes or Tasks, and what the assistant proposes deleting once you approve it, waits here 30 days before it is purged.
        </Blank>
      ) : (
        <ul className="bin-list" aria-label="Recycle bin">
          {list.map((b) => (
            <li key={b.id} className="bin-item">
              <div className="bin-head">
                <span className="badge">{kindLabel(b)}</span>
                <span className="ref-chip bin-ref">{b.ref}</span>
                <b className="bin-title">{b.title}</b>
                <button type="button" className="btn-secondary btn-sm" disabled={busy === b.id} aria-label={`Restore ${b.ref}`} onClick={() => void restore(b)}>
                  {busy === b.id ? 'Restoring…' : 'Restore'}
                </button>
              </div>
              {b.reason && <div className="bin-reason">{b.reason}</div>}
              <div className="bin-meta faint">
                {b.topic && <span className="chip">{b.topic}</span>}
                {b.kind === 'task' && <span>{STATUSES.find((s) => s.id === b.of)?.label ?? b.of}</span>}
                {b.subtasks > 0 && <span>with {b.subtasks === 1 ? '1 sub-task' : `${b.subtasks} sub-tasks`}</span>}
                <span>Deleted by {b.deletedBy === 'you' ? 'you' : 'the AI, approved by you'}</span>
                <span title={new Date(b.deletedAt).toLocaleString()}>{when(b.deletedAt)}</span>
                <span title={new Date(b.purgeAt).toLocaleString()}>{purgeWords(b.purgeAt)}</span>
              </div>
              {b.text.trim() && (
                <details className="bin-text">
                  <summary>{b.kind === 'task' ? 'Details' : 'Text'}</summary>
                  <Markdown text={b.text} />
                </details>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
