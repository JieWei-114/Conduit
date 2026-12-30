import { describe, expect, it } from 'vitest';
import { today, type TodayInput } from './today';

const task = (n: number, extra: string | null = null) => ({ id: `t${n}`, ref: `T${n}`, title: `Task ${n}`, extra, topic: null });
const none: TodayInput = { inbox: 0, blocking: 0, waits: [], ci: [], looks: [], overdue: [], dueSoon: [], inProgress: [], day: '2026-01-10' };

describe('what to do first', () => {
  it('puts what somebody stands still for first, then what is broken, late, due, and the rest', () => {
    const rows = today({
      ...none,
      inbox: 3,
      blocking: 1,
      waits: [{ app: 'com.example.app', name: 'Other', items: [{ id: '1', title: 'Asks to go on', about: 'Codex', at: 0 }] }],
      ci: [{ source: 'shop', at: '', problem: null, heads: [{ name: 'test', red: true, task: 't9', url: null, at: null }, { name: 'lint', red: false, task: null, url: null, at: null }], issues: [{ number: 4, title: 'Slow', url: 'https://x/4', at: '' }] }],
      overdue: [task(1, '2026-01-02')],
      dueSoon: [task(2, '2026-01-12'), task(3, '2026-01-10')],
      inProgress: [{ ...task(5), next: 'write the test' }, task(6)],
    });

    expect(rows.map((r) => r.ref ?? r.title)).toEqual([
      'Answer 1 question in the inbox',
      'Asks to go on',
      'CI is red: test',
      'T1',
      'T3',
      'Decide on 2 proposals and questions in the inbox',
      'T2',
      'T5',
      '#4 Slow',
    ]);
  });

  it('names a task once, for the most pressing reason it has', () => {
    const t = task(1, '2026-01-02');
    const rows = today({ ...none, looks: [{ task: t, why: 'overdue since 2026-01-02' } as never], overdue: [t], inProgress: [{ ...t, next: 'go on' }] });
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ why: 'overdue since 2026-01-02', look: true });
  });

  it('leaves out a red pipeline whose task the user closed', () => {
    const head = { name: 'test', red: true, task: 't9', url: null, at: null };
    const of = (known: boolean) => today({ ...none, ci: [{ source: 'shop', at: '', problem: null, heads: [{ ...head, known }], issues: [] }] });
    expect(of(false)).toHaveLength(1);
    expect(of(true)).toEqual([]);
  });

  it('has nothing to say when nothing waits', () => expect(today(none)).toEqual([]));
});
