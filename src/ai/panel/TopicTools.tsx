import { useEffect, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { call, type Topic } from './api';

/** The topic shown, renamed, merged into another (its name given) or deleted: on the pages that
 *  list by topic (Tasks, Notes). */
export function TopicTools({ name, topics, onRenamed, onDeleted, onError }: { name: string; topics: Topic[]; onRenamed: (n: string) => void; onDeleted: () => void; onError: (e: string) => void }) {
  const others = topics.map((t) => t.name).filter((t) => t !== name);
  const mine = topics.find((t) => t.name === name);
  const [renaming, setRenaming] = useState(false);
  const [to, setTo] = useState(name);
  // the new name is another topic's: merged into it once the user says so
  const [mergeInto, setMergeInto] = useState<string | null>(null);
  // its summaries told of it: kept as versions of the other's only when the user says so (by
  // default when the other has none, so nothing reads as the other's that is not)
  const into = topics.find((t) => t.name.toLowerCase() === (mergeInto ?? '').toLowerCase());
  const [keepSummaries, setKeepSummaries] = useState(false);
  useEffect(() => setKeepSummaries(!into?.summaries), [into?.name, into?.summaries]);
  const del = useArmedConfirm();
  const rename = async (merge = false) => {
    const n = to.trim();
    if (!n || n === name) return setRenaming(false);
    try {
      await call('POST', '/tasks/topics/rename', { old: name, new: n, merge, summaries: keepSummaries ? 'keep' : 'drop' });
      setRenaming(false);
      setMergeInto(null);
      // merged: the topic it went into, by its own name
      onRenamed(others.find((o) => o.toLowerCase() === n.toLowerCase()) ?? n);
    } catch (e) {
      const m = (e as Error).message;
      if (m.startsWith('there is a topic named')) setMergeInto(n);
      else onError(m);
    }
  };
  return (
    <div className="topic-tools">
      {renaming ? (
        <form
          className="inline grow"
          onSubmit={(e) => {
            e.preventDefault();
            void rename();
          }}
        >
          <input aria-label="Topic's new name" list="topic-names" className="grow" value={to} autoFocus placeholder="A new name, or another topic's to merge into it" onChange={(e) => (setTo(e.target.value), setMergeInto(null))} onKeyDown={(e) => e.key === 'Escape' && setRenaming(false)} />
          <button className="btn-secondary btn-sm">Rename</button>
          <datalist id="topic-names">
            {others.map((o) => (
              <option key={o} value={o} />
            ))}
          </datalist>
          {mergeInto && (
            <span className="status warn task-ask" role="status">
              <span className="grow">
                {mergeInto} is a topic already. Merge {name} into it? Its tasks, notes and instructions go to {mergeInto}.
              </span>
              {!!mine?.summaries && (
                <label className="check m-0 task-ask-check">
                  <input type="checkbox" checked={keepSummaries} onChange={(e) => setKeepSummaries(e.target.checked)} />
                  <span>
                    Keep its {mine.summaries === 1 ? 'summary' : `${mine.summaries} summaries`}
                    {into?.summaries ? ` in ${mergeInto}'s history (the newest becomes its current summary)` : ` as ${mergeInto}'s`}
                  </span>
                </label>
              )}
              <button type="button" className="btn-primary btn-sm" onClick={() => void rename(true)}>
                Merge into {mergeInto}
              </button>
            </span>
          )}
        </form>
      ) : (
        <>
          <span className="faint grow">Topic {name}</span>
          <button type="button" className="btn-ghost btn-sm" title="Rename it, or give another topic's name to merge into that one" onClick={() => setRenaming(true)}>
            Rename or merge
          </button>
          <button
            type="button"
            className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`}
            onBlur={del.disarm}
            title="Its tasks and notes stay, without a topic; its instructions and summaries go"
            onClick={async () => {
              if (!del.isArmed('d')) return del.arm('d');
              try {
                await call('POST', '/tasks/topics/delete', { name });
                onDeleted();
              } catch (e) {
                onError((e as Error).message);
              }
            }}
          >
            {del.showsArmed('d') ? confirmLabel('delete it: its tasks and notes stay, without a topic') : 'Delete topic'}
          </button>
        </>
      )}
    </div>
  );
}
