import { useMemo, useState } from 'react';
import { NOTE_KINDS, call, type Meaning, type NoteKind } from './api';
import { MeaningOffer } from './Meaning';
import { layout } from './mapLayout';
import { Blank, ErrorLine, useLoad } from './ui';

export interface NoteLine {
  id: string;
  ref: string;
  title: string;
  kind: NoteKind;
  topic: string | null;
  /** it may say the same thing as the one it is beside */
  same?: boolean;
}
interface MapData {
  notes: NoteLine[];
  links: [number, number][];
  /** pairs that may say the same thing */
  same: [number, number][];
  /** a note, and the topic nearly all the notes closest to it are in */
  elsewhere: [number, string][];
}
const W = 1000;
const H = 620;
const PAD = 40;

/** The notes laid out by what they mean: close together, about the same thing. Under it, what it
 *  shows that is worth doing something about. */
export function NotesMap({ m, topic, onTopic, selected, onOpen }: { m: Meaning | null; topic: string; onTopic: (t: string) => void; selected: string | null; onOpen: (id: string) => void }) {
  const { value, error, setError } = useLoad(() => call<MapData>('GET', '/notes/map'), ['notes', 'meaning', 'topics']);
  const [over, setOver] = useState<number | null>(null);
  const notes = value?.notes ?? [];
  const links = value?.links ?? [];
  // laid out again only when the notes or what joins them change, not when one is renamed
  const shape = JSON.stringify([notes.map((n) => n.id), links]);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const at = useMemo(() => layout(notes.length, links).map((p) => ({ x: PAD + p.x * (W - 2 * PAD), y: PAD + p.y * (H - 2 * PAD) })), [shape]);
  if (!value) return <ErrorLine error={error} />;
  if (!notes.length) {
    return (
      <Blank title={m?.state === 'off' ? 'The map needs search by meaning' : 'Nothing to lay out yet'}>
        Notes about the same thing are put close together.
        <MeaningOffer m={m} onError={setError} />
      </Blank>
    );
  }
  // a topic's name stands at the middle of its notes, the few largest: more would cover them
  const topics = [...new Set(notes.map((n) => n.topic).filter((t): t is string => !!t))]
    .map((name) => {
      const mine = notes.flatMap((n, i) => (n.topic === name ? [at[i]] : []));
      const mid = (k: 'x' | 'y') => mine.map((p) => p[k]).sort((a, b) => a - b)[mine.length >> 1];
      return { name, n: mine.length, x: mid('x'), y: mid('y') };
    })
    .sort((a, b) => b.n - a.n);
  const shown = over ?? notes.findIndex((n) => n.id === selected);
  const beside = new Set(links.filter((l) => l.includes(shown)).flat());
  const kindOf = (k: NoteKind) => NOTE_KINDS.find((x) => x.id === k)?.one;
  const line = (i: number) => (
    <button type="button" className="map-note" onClick={() => onOpen(notes[i].id)} onMouseEnter={() => setOver(i)} onMouseLeave={() => setOver(null)} onFocus={() => setOver(i)} onBlur={() => setOver(null)}>
      <span className="ref-no">{notes[i].ref}</span> <span>{notes[i].title}</span>
    </button>
  );
  return (
    <div className="notes-map">
      <ErrorLine error={error} />
      <div className="hint m-0">Each dot is a note; the closer two are, the closer what they say. Pick a dot to read it, or a topic to see where its notes are.</div>
      <div className="map-topics" role="group" aria-label="Topic on the map">
        {topics.map((t) => (
          <button key={t.name} type="button" className={`chip-pick ${topic === t.name ? 'on' : ''}`} aria-pressed={topic === t.name} onClick={() => onTopic(topic === t.name ? '' : t.name)}>
            {t.name} <span className="faint">{t.n}</span>
          </button>
        ))}
      </div>
      <div className="map-plot">
        <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label={`A map of ${notes.length} notes; the list holds the same ones`}>
          {links.map(([a, b]) => (
            <line key={`${a}-${b}`} x1={at[a].x} y1={at[a].y} x2={at[b].x} y2={at[b].y} className={shown === a || shown === b ? 'on' : ''} />
          ))}
          {notes.map((n, i) => (
            <g key={n.id} className={`map-dot ${topic && n.topic === topic ? 'map-topic' : topic ? 'map-rest' : ''} ${i === shown ? 'map-on' : beside.has(i) ? 'map-beside' : ''}`} onMouseEnter={() => setOver(i)} onMouseLeave={() => setOver(null)} onClick={() => onOpen(n.id)}>
              <circle cx={at[i].x} cy={at[i].y} r={14} className="map-hit" />
              <circle cx={at[i].x} cy={at[i].y} r={i === shown ? 8 : 5.5} />
            </g>
          ))}
          {topics.slice(0, 6).map((t) => (
            <text key={t.name} x={t.x} y={t.y} className={topic && topic !== t.name ? 'map-rest' : ''}>
              {t.name}
            </text>
          ))}
        </svg>
        {over !== null && notes[over] && (
          <div className="map-tip" style={{ left: `${(at[over].x / W) * 100}%`, top: `${(at[over].y / H) * 100}%`, transform: `translate(${at[over].x > W / 2 ? 'calc(-100% - 14px)' : '14px'}, ${at[over].y > H / 2 ? '-100%' : '0'})` }}>
            <b>
              {notes[over].ref} {notes[over].title}
            </b>
            <span>{[kindOf(notes[over].kind), notes[over].topic].filter(Boolean).join(' · ')}</span>
          </div>
        )}
      </div>
      {value.same.length > 0 && (
        <section aria-label="Worth comparing">
          <div className="tasks-group-head">Worth comparing · {value.same.length}</div>
          <div className="hint m-0">Two notes much closer to each other than to any third: maybe one would do.</div>
          <ul className="map-pairs">
            {value.same.map(([a, b]) => (
              <li key={`${a}-${b}`}>
                {line(a)}
                {line(b)}
              </li>
            ))}
          </ul>
        </section>
      )}
      {value.elsewhere.length > 0 && (
        <section aria-label="Maybe another topic">
          <div className="tasks-group-head">Maybe another topic · {value.elsewhere.length}</div>
          <div className="hint m-0">The notes closest to each of these are nearly all in one other topic.</div>
          <ul className="map-pairs">
            {value.elsewhere.map(([i, t]) => (
              <li key={i}>
                {line(i)}
                <span className="hint m-0">
                  {notes[i].topic ? `In ${notes[i].topic}` : 'In no topic'}; its closest are in {t}
                </span>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}

/** Beside an open note: the ones closest to it. */
export function Related({ id, onOpen }: { id: string; onOpen: (id: string) => void }) {
  const list = useLoad(() => call<NoteLine[]>('GET', `/notes/${id}/related`), ['notes', 'meaning'], [id]).value ?? [];
  if (!list.length) return null;
  return (
    <section className="note-related" aria-label="Close to this one">
      <div className="tasks-group-head">Close to this one</div>
      <ul className="map-pairs">
        {list.map((n) => (
          <li key={n.id}>
            <button type="button" className="map-note" onClick={() => onOpen(n.id)}>
              <span className="ref-no">{n.ref}</span> <span>{n.title}</span>
            </button>
            {n.same && <span className="text-warn">Maybe the same thing: compare them</span>}
          </li>
        ))}
      </ul>
    </section>
  );
}
