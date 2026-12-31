import { isDriver, type Driver } from './dbText';

export const LS_CONNS = 'conduit.db.conns.v1';
export const LS_QUERIES = 'conduit.db.queries.v1';

/** A query kept under a name. `conn` is the name of the saved connection it was written on, never
 *  its URL: that stays with the connection, and its password in the Keychain. */
export interface SavedQuery {
  name: string;
  driver: Driver;
  conn?: string;
  query: string;
}

export function loadQueries(): SavedQuery[] {
  let all: unknown;
  try {
    all = JSON.parse(localStorage.getItem(LS_QUERIES) ?? '[]');
  } catch {
    return [];
  }
  if (!Array.isArray(all)) return [];
  return all
    .filter((q) => q && typeof q.name === 'string' && q.name && typeof q.query === 'string' && isDriver(q.driver))
    .map((q) => ({ name: q.name, driver: q.driver, query: q.query, ...(typeof q.conn === 'string' && q.conn ? { conn: q.conn } : {}) }));
}

export const DRIVER_NAME: Record<Driver, string> = { postgres: 'PostgreSQL', mysql: 'MySQL', mongodb: 'MongoDB', clickhouse: 'ClickHouse' };

interface Conn {
  name: string;
  driver: Driver;
  url: string;
}

/** The connection a saved query opens on, and what to tell the user when it is not simply the one
 *  they are on. `here` is the tab they are in: its connection, by name when it is a saved one. An
 *  empty `url` leaves the choice to them, rather than guess where a query may run. */
export function whereToOpen(q: SavedQuery, conns: Conn[], here: Omit<Conn, 'name'> & { picked: string; at: string }): { url: string; picked?: string; note?: string } {
  const saved = conns.find((c) => c.name === q.conn);
  if (saved && saved.driver === q.driver) {
    const differs = here.url.trim() && here.picked !== saved.name;
    return {
      url: saved.url,
      picked: saved.name,
      note: differs ? `This tab is on "${saved.name}", where the query was saved, not on ${here.picked ? `"${here.picked}"` : here.at}, where you were.` : undefined,
    };
  }
  const pick = `Choose a ${DRIVER_NAME[q.driver]} connection before you run it.`;
  if (saved) return { url: '', note: `It was saved on "${saved.name}", which is a ${DRIVER_NAME[saved.driver]} connection now. ${pick}` };
  if (q.conn) return { url: '', note: `It was saved on "${q.conn}", which is no longer among your saved connections. ${pick}` };
  // saved with no connection of its own: the one the user is on, when it speaks the same language
  if (here.driver === q.driver && here.url.trim())
    return { url: here.url, picked: here.picked || undefined, note: `It was saved without a connection, so this tab is on the one you were on: ${here.picked ? `"${here.picked}"` : here.at}.` };
  return { url: '', note: `It was saved without a connection. ${pick}` };
}
