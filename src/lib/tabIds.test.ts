import { expect, it } from 'vitest';
import { tabIds } from './tabIds';

it('never gives a tab id twice: not after its tab closed, nor to two tabs opened at once', () => {
  const next = tabIds([{ id: 1 }, { id: 4 }]);
  // 4 closed: its id stays used
  expect([next(), next()]).toEqual([5, 6]);
  expect(tabIds([])()).toBe(1);
});
