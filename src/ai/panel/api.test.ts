import { describe, expect, it } from 'vitest';
import { dueOf } from './api';

describe('due dates', () => {
  const now = new Date(2026, 11, 8, 15, 30);
  it('say how close they are, by calendar day', () => {
    expect(dueOf('2026-12-06', now)).toEqual({ text: 'overdue 2d', level: 'over' });
    expect(dueOf('2026-12-08', now)?.text).toBe('due today');
    expect(dueOf('2026-12-09', now)?.text).toBe('due tomorrow');
    expect(dueOf('2026-12-11', now)).toEqual({ text: 'due in 3d', level: 'soon' });
    expect(dueOf('2026-12-20', now)?.level).toBe('later');
    expect(dueOf(null, now)).toBeNull();
  });
});
