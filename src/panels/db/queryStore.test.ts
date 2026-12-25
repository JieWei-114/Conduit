import { describe, expect, it } from 'vitest';
import { whereToOpen, type SavedQuery } from './queryStore';

const conns = [
  { name: 'staging', driver: 'postgres' as const, url: 'postgres://staging/app' },
  { name: 'live', driver: 'postgres' as const, url: 'postgres://live/app' },
  { name: 'moved', driver: 'mysql' as const, url: 'mysql://moved/app' },
];
const on = (picked: string, url: string, driver: SavedQuery['driver'] = 'postgres') => ({ picked, url, driver, at: 'typed.test/app' });
const saved = (conn?: string): SavedQuery => ({ name: 'q', driver: 'postgres', conn, query: 'delete from t' });

describe('where a saved query opens', () => {
  it('opens on its own connection, and says so when the user was on another', () => {
    expect(whereToOpen(saved('staging'), conns, on('staging', 'postgres://staging/app'))).toEqual({ url: 'postgres://staging/app', picked: 'staging', note: undefined });
    const other = whereToOpen(saved('staging'), conns, on('live', 'postgres://live/app'));
    expect(other.url).toBe('postgres://staging/app');
    expect(other.note).toMatch(/"staging".*not on "live"/);
  });

  it('never lands on the connection the user is on when its own is gone or is another database now', () => {
    for (const conn of ['deleted', 'moved']) {
      const r = whereToOpen(saved(conn), conns, on('live', 'postgres://live/app'));
      expect(r.url).toBe('');
      expect(r.picked).toBeUndefined();
      expect(r.note).toContain(`"${conn}"`);
    }
  });

  it('saved without a connection, takes the one the user is on only when it is the same kind, and says which', () => {
    expect(whereToOpen(saved(), conns, on('', 'postgres://typed.test/app'))).toMatchObject({ url: 'postgres://typed.test/app', note: expect.stringContaining('typed.test/app') });
    expect(whereToOpen(saved(), conns, on('moved', 'mysql://moved/app', 'mysql')).url).toBe('');
  });
});
