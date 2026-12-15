import { describe, expect, it } from 'vitest';
import { checkScale } from './scale';

describe('a scale typed in the Deploy panel', () => {
  it('refuses what is not a whole number of pods instead of reading it as another one', () => {
    // "-1" once lost its sign and became a scale to 1
    expect(checkScale('-1', 2)).toEqual({ replicas: null, error: 'The number of pods cannot be negative.' });
    expect(checkScale('1.5', 2).error).toMatch(/whole number/);
    expect(checkScale('3a', 2).error).toMatch(/whole number/);
    expect(checkScale('10001', 2).error).toMatch(/At most 10,000/);
    expect(checkScale('', 2)).toEqual({ replicas: null });
  });

  it('warns on a large jump, not on an ordinary change or a scale down', () => {
    expect(checkScale('1000', 2).warn).toBe('That adds 998 pods at once (from 2 to 1000): check the cluster has room for them.');
    expect(checkScale('80', 20).warn).toBeDefined();
    expect(checkScale('5', 2)).toEqual({ replicas: 5, warn: undefined });
    expect(checkScale('0', 30)).toEqual({ replicas: 0, warn: undefined });
  });

  it('from 0, only when it adds 50 or more: bringing back a Deployment scaled to none is ordinary', () => {
    expect(checkScale('10', 0)).toEqual({ replicas: 10, warn: undefined });
    expect(checkScale('49', 0).warn).toBeUndefined();
    expect(checkScale('50', 0).warn).toMatch(/adds 50 pods at once/);
  });
});
