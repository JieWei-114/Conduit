import { useEffect, useState } from 'react';
import { ConfirmButton } from '../../components/ConfirmButton';
import { SaveAs } from '../../components/SaveAs';
import { Section } from '../../components/ui';
import { useFlash } from '../../hooks/useFlash';
import { onOpenItem } from '../../lib/nav';
import type { Driver } from './dbText';
import { DRIVER_NAME, type SavedQuery } from './queryStore';

/** From this many, a field to find one by. */
const LONG_LIST = 8;

/** The saved queries of the DB panel: save the one in the tab, open one in a tab, rename, delete. */
export function SavedQueries({
  queries,
  onChange,
  now,
  opened,
  onSaved,
  onOpen,
  onRenamed,
}: {
  queries: SavedQuery[];
  onChange: (next: SavedQuery[]) => void;
  /** the query in the tab, and the saved connection it is on */
  now: { driver: Driver; query: string; conn: string };
  /** the saved query this tab holds, and its text when it was opened or saved */
  opened?: { name: string; query: string };
  onSaved: (q: SavedQuery) => void;
  onOpen: (q: SavedQuery) => void;
  onRenamed: (from: string, to: string) => void;
}) {
  const [find, setFind] = useState('');
  const [msg, flash, bad] = useFlash(2500);
  const long = queries.length > LONG_LIST;
  const words = long ? find.toLowerCase().split(/\s+/).filter(Boolean) : [];
  const shown = queries
    .filter((q) => words.every((w) => `${q.name} ${q.conn ?? ''} ${DRIVER_NAME[q.driver]} ${q.query}`.toLowerCase().includes(w)))
    .sort((a, b) => a.name.localeCompare(b.name));
  // the tab's own saved query is saved over without asking, unless another tab changed it meanwhile
  const own = queries.find((q) => q.name === opened?.name && q.query === opened.query)?.name;

  useEffect(() =>
    onOpenItem('db-query', (name) => {
      const q = queries.find((x) => x.name === name);
      if (q) onOpen(q);
    }),
  );

  return (
    <Section
      title={
        <>
          Saved queries
          {queries.length > 0 && <span className="count"> ({queries.length})</span>}
        </>
      }
      className="saved-queries"
    >
      <div className="saved-bar">
        <SaveAs
          key={opened?.name ?? ''}
          label="Save query"
          placeholder="Name for this query"
          suggested={opened?.name}
          existing={queries.map((q) => q.name)}
          current={own}
          canSave={() => (now.query.trim() ? null : 'Write a query first')}
          onSave={(name) => {
            const q: SavedQuery = { name, driver: now.driver, query: now.query, ...(now.conn ? { conn: now.conn } : {}) };
            onChange([...queries.filter((x) => x.name !== name), q]);
            onSaved(q);
            return `Saved "${name}"`;
          }}
          onMessage={flash}
        />
      </div>
      {msg && (
        <div className={`toast ${bad ? 'toast-bad' : ''}`} role={bad ? 'alert' : 'status'}>
          {msg}
        </div>
      )}
      {queries.length === 0 && <div className="hint">Keep a query you run often under a name. It opens in a tab and runs only when you press Run.</div>}
      {long && <input placeholder="Find by name, connection or text" aria-label="Find a saved query" value={find} onChange={(e) => setFind(e.target.value)} />}
      {queries.length > 0 && (
        <div className="keylist" role="list" aria-label="Saved queries">
          {shown.map((q) => (
            <div key={q.name} role="listitem" className={`saved-query ${q.name === opened?.name ? 'keyrow-active' : ''}`}>
              <button type="button" className="keyrow" title={`Open in a tab (does not run it):\n${q.query}`} onClick={() => onOpen(q)}>
                <span className="kname">{q.name}</span>
                <span className="kname faint">{[DRIVER_NAME[q.driver], q.conn].filter(Boolean).join(' · ')}</span>
              </button>
              <SaveAs
                label="Rename"
                placeholder="New name"
                suggested={q.name}
                onSave={(name) => {
                  if (name === q.name) return;
                  if (queries.some((x) => x.name === name)) return { keepOpen: `"${name}" already exists: choose another name.` };
                  // the tabs first: one whose saved query is not in the list lets go of it
                  onRenamed(q.name, name);
                  onChange(queries.map((x) => (x.name === q.name ? { ...x, name } : x)));
                  return `Renamed "${q.name}" to "${name}"`;
                }}
                onMessage={flash}
              />
              <ConfirmButton
                action="delete"
                title={`Delete the saved query ${q.name}`}
                onConfirm={() => {
                  onChange(queries.filter((x) => x.name !== q.name));
                  flash(`Deleted "${q.name}"`);
                }}
              >
                Delete
              </ConfirmButton>
            </div>
          ))}
          {shown.length === 0 && <div className="hint">No saved query matches.</div>}
        </div>
      )}
    </Section>
  );
}
