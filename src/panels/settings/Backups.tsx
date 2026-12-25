import { useEffect, useState } from 'react';
import { call, size } from '../../ai/panel/api';
import { ConfirmChange } from '../../components/ConfirmChange';
import { Section } from '../../components/ui';
import { plural } from '../../lib/text';

interface Backup {
  name: string;
  why: 'daily' | 'upgrade' | 'restore';
  day: string;
  /** when it was written; none when only its day is known */
  at: string | null;
  size: number;
  tasks: number | null;
  notes: number | null;
  /** why it cannot be put back */
  unusable?: string;
}

const WHY: Record<Backup['why'], string> = { daily: 'Daily copy', upgrade: 'Before an update of Conduit', restore: 'Before a restore' };

function madeAt(b: Backup): string {
  if (b.at) return new Date(b.at).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
  return new Date(`${b.day}T00:00`).toLocaleDateString([], { dateStyle: 'medium' });
}

function holds(b: Backup): string {
  return [b.tasks != null && plural(b.tasks, 'task'), b.notes != null && plural(b.notes, 'note'), size(b.size)].filter(Boolean).join(' · ');
}

/** The copies of the AI panel's data Conduit makes, and putting one back. */
export function Backups() {
  const [list, setList] = useState<Backup[] | null>(null);
  const [error, setError] = useState('');
  const [picked, setPicked] = useState<Backup | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState('');
  const [done, setDone] = useState('');

  const read = () =>
    call<Backup[]>('GET', '/backups').then(
      (l) => {
        setList(l);
        setError('');
      },
      (e: Error) => setError(e.message),
    );
  useEffect(() => void read(), []);

  const restore = async (b: Backup) => {
    setBusy(true);
    setFailed('');
    try {
      await call('POST', '/backups/restore', { name: b.name });
      setPicked(null);
      setDone(`Restored the AI panel as it was on ${madeAt(b)}. What you had until now is in the list as "${WHY.restore}".`);
      await read();
    } catch (e) {
      setFailed((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div id="backups">
      <Section
        title="Backups"
        hint="Conduit copies the AI panel's data (tasks, notes, rules and the rest) once a day, and before an update or a restore. Saved connections, requests and environments are not in these copies and have no backup."
      >
        {error && (
          <div className="status bad">
            <span role="status">{error}</span>
          </div>
        )}
        {done && (
          <div className="status ok">
            <span role="status">{done}</span>
          </div>
        )}
        {list?.length === 0 && <div className="hint">No copies yet. The first is made while Conduit runs.</div>}
        {!!list?.length && (
          <ul className="backup-list" aria-label="Backups">
            {list.map((b) => (
              <li key={b.name}>
                <div className="grow">
                  <div>
                    <b>{madeAt(b)}</b> <span className="faint">{WHY[b.why]}</span>
                  </div>
                  <div className="hint m-0">{b.unusable ? <span className="text-bad">Cannot be restored: {b.unusable}.</span> : holds(b)}</div>
                </div>
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  disabled={!!b.unusable}
                  aria-label={`Restore the copy of ${madeAt(b)}`}
                  title={b.name}
                  onClick={() => {
                    setFailed('');
                    setDone('');
                    setPicked(b);
                  }}
                >
                  Restore…
                </button>
              </li>
            ))}
          </ul>
        )}
      </Section>
      {picked && (
        <ConfirmChange
          title={`Restore the copy of ${madeAt(picked)}?`}
          where={`${WHY[picked.why]} · ${holds(picked)}`}
          prod={false}
          confirm="Restore"
          busy={busy}
          error={failed}
          onConfirm={() => void restore(picked)}
          onCancel={() => setPicked(null)}
        >
          <div className="confirm-what">
            <b>Replaced</b> with what the copy holds: the AI panel's tasks, notes, topics, inbox, agents, skills, instructions, rules, activity and
            recycle bin. What you added or changed there since then goes.
          </div>
          <div className="confirm-what">
            <b>Not touched:</b> saved connections, requests, environments and their secrets, files under Sources, pictures and videos, agent tokens, and
            the assistants connected now. If the assistant is paused or a tool is switched off, it stays so.
          </div>
          <div className="confirm-what">What you have now is copied first, so you can come back to it from this list.</div>
        </ConfirmChange>
      )}
    </div>
  );
}
