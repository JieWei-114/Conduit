import { expect, it } from 'vitest';
import { verdict } from './AtOnce';

it('says more successes than expected is a fault, fewer is not a pass, and an unknown is never one', () => {
  expect(verdict(1, 1).tone).toBe('ok');
  expect(verdict(3, 1)).toEqual({ tone: 'bad', text: '3 succeeded, but only 1 should. Something let the extra ones through.' });
  expect(verdict(0, 1).tone).toBe('bad');
  // 19 timed out: any of them may have claimed it too
  expect(verdict(1, 1, 19).tone).toBe('warn');
  expect(verdict(2, 1, 5).tone).toBe('bad');
});
