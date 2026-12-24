import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { Markdown } from './ui';
import { everyMinute } from './RulesPage';
import { layout } from './mapLayout';
import { workingWords } from './OverviewPage';
import { matchesShow } from './TasksPage';
import { shownSessions, times } from './SessionsPage';
import type { Session, Task } from './api';

describe('Markdown in the panel', () => {
  it('keeps a single line break as typed (a handoff read as one paragraph lost its lines)', () => {
    const html = renderToStaticMarkup(<Markdown text={'Done: the fix\nNext: run the e2e\n\n```\na\nb\n```'} />);
    expect(html).toContain('Done: the fix<br/>');
    expect(html).toContain('Next: run the e2e');
    // code keeps its own lines, with no break put in
    expect(html).toContain('a\nb');
  });
});

describe('the usage chart', () => {
  it('draws every minute of the hour, a minute with no call as 0 rather than a gap', () => {
    const now = Date.parse('2026-12-14T10:30:20Z');
    const pts = everyMinute([{ minute: '2026-12-14T10:28', calls: 4 }], now);
    expect(pts).toHaveLength(60);
    expect(pts[59]).toEqual({ t: Date.parse('2026-12-14T10:30:00Z'), v: 0 });
    expect(pts[57]).toEqual({ t: Date.parse('2026-12-14T10:28:00Z'), v: 4 });
    expect(pts.every((p) => p.v >= 0)).toBe(true);
  });
});

describe('the map of notes', () => {
  it('puts joined notes closer than others, the same way each time, inside its frame', () => {
    const links: [number, number][] = [[0, 1], [1, 2], [0, 2], [3, 4], [4, 5], [3, 5]];
    const at = layout(6, links);
    const far = (a: number, b: number) => Math.hypot(at[a].x - at[b].x, at[a].y - at[b].y);
    expect(Math.max(far(0, 1), far(1, 2), far(3, 4), far(4, 5))).toBeLessThan(Math.min(far(0, 3), far(1, 4), far(2, 5)));
    expect(layout(6, links)).toEqual(at);
    expect(at.every((p) => p.x >= 0 && p.x <= 1 && p.y >= 0 && p.y <= 1)).toBe(true);
    expect(layout(1, [])).toEqual([{ x: 0.5, y: 0.5 }]);
  });
});

describe('the overview', () => {
  it('names who is working in a few words, rather than one of many', () => {
    const s = (project: string | null, client: string) => ({ project, client });
    expect(workingWords([s(null, 'Claude Code 2.1'), s(null, 'Claude Code 2.2'), s('conduit', 'Claude Code 2.1'), s('a', 'x'), s('b', 'x'), s('c', 'x')])).toBe('Claude Code ×2, conduit, 3 more');
    expect(workingWords([s(null, 'Cursor 1.0')])).toBe('Cursor');
  });

  it("opens Tasks on what a card counts; a task the person is still on is not overdue", () => {
    const now = new Date(2026, 11, 14, 10);
    const t = (x: Partial<Task>) => ({ status: 'open', due: null, snoozeUntil: null, closedAt: null, ...x }) as Task;
    expect(matchesShow(t({ due: '2026-12-10' }), 'overdue', now)).toBe(true);
    expect(matchesShow(t({ due: '2026-12-10', snoozeUntil: '2026-12-16' }), 'overdue', now)).toBe(false);
    expect(matchesShow(t({ due: '2026-12-10', snoozeUntil: '2026-12-13' }), 'overdue', now)).toBe(true);
    expect(matchesShow(t({ due: '2026-12-20' }), 'overdue', now)).toBe(false);
    expect(matchesShow(t({ status: 'done', closedAt: '2026-12-12T09:00:00Z' }), 'done_week', now)).toBe(true);
    expect(matchesShow(t({ status: 'done', closedAt: '2026-11-30T09:00:00Z' }), 'done_week', now)).toBe(false);
    expect(matchesShow(t({ status: 'wont_do', closedAt: '2026-12-12T09:00:00Z' }), 'done_week', now)).toBe(false);
  });
});

describe('the sessions list', () => {
  const s = (x: Partial<Session>) => ({ id: Math.random().toString(), name: 'x', client: 'Claude Code 2.1', calls: 0, endedAt: null, startedAt: '2026-12-14T10:00:00Z', lastAt: '2026-12-14T10:00:00Z', ...x }) as Session;
  const now = Date.parse('2026-12-14T10:05:00Z');

  it('leaves out a connection that made no call, and folds a probe opened beside a working one', () => {
    const worked = s({ calls: 3, startedAt: '2026-12-14T10:00:01Z', lastAt: '2026-12-14T10:04:00Z' });
    const probe = s({ calls: 0, startedAt: '2026-12-14T10:00:00Z' });
    const alone = s({ calls: 0, client: 'Cursor 1', startedAt: '2026-12-14T09:00:00Z' });
    expect(shownSessions([worked, probe, alone], 'calls', now)).toEqual([worked]);
    expect(shownSessions([worked, probe, alone], 'all', now)).toEqual([worked, alone]);
    expect(shownSessions([worked, probe, alone], 'working', now)).toEqual([worked]);
  });

  it('says how long it was at work, not the hours it sat idle before it was closed', () => {
    const idleTillNextStart = times({ calls: 5, startedAt: '2026-12-11T07:20:00Z', lastAt: '2026-12-11T08:00:00Z', endedAt: '2026-12-14T01:21:00Z' });
    expect(idleTillNextStart).toMatch(/\(40 min\) · ended /);
    expect(idleTillNextStart).not.toMatch(/66 h/);
    expect(times({ calls: 5, startedAt: '2026-12-11T07:20:00Z', lastAt: '2026-12-11T08:00:00Z', endedAt: '2026-12-11T08:05:00Z' })).toMatch(/\(40 min\)$/);
  });
});
