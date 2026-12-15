import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { relist, targetProd } from './KubeTarget';

describe('a Deployment that says production', () => {
  const t = { kubeconfig: '', context: 'dev', namespace: 'apps', deployment: 'api' };
  it('is told by its context, namespace, name or kubeconfig file', () => {
    expect(targetProd(t)).toBe(false);
    expect(targetProd({ ...t, context: 'prod-eu' })).toBe(true);
    expect(targetProd({ ...t, namespace: 'prod' })).toBe(true);
    expect(targetProd({ ...t, deployment: 'api-prod' })).toBe(true);
    expect(targetProd({ ...t, kubeconfig: '~/.kube/prod.yaml' })).toBe(true);
  });
  it('not by a folder on the way to the kubeconfig, or a word that only contains it', () => {
    expect(targetProd({ ...t, kubeconfig: '/Users/live/.kube/config' })).toBe(false);
    expect(targetProd({ ...t, deployment: 'product-api' })).toBe(false);
  });
});

describe('reading the chosen Deployment again', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('only while its panel is on screen', async () => {
    let shown = false;
    const read = vi.fn(() => Promise.resolve());
    const stop = relist(1000, () => shown, read);
    await vi.advanceTimersByTimeAsync(3000);
    expect(read).not.toHaveBeenCalled();
    shown = true;
    await vi.advanceTimersByTimeAsync(1000);
    expect(read).toHaveBeenCalledTimes(1);
    stop();
    await vi.advanceTimersByTimeAsync(5000);
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('never a second time while one is still out (a slow cluster got a pile of LISTs)', async () => {
    let answer: () => void = () => {};
    const read = vi.fn(() => new Promise<void>((r) => (answer = r)));
    const stop = relist(1000, () => true, read);
    await vi.advanceTimersByTimeAsync(5000);
    expect(read).toHaveBeenCalledTimes(1);
    answer();
    await vi.advanceTimersByTimeAsync(1000);
    expect(read).toHaveBeenCalledTimes(2);
    stop();
  });

  it('carries on after a read that failed', async () => {
    const read = vi.fn(() => Promise.reject(new Error('down')));
    const stop = relist(1000, () => true, read);
    await vi.advanceTimersByTimeAsync(2000);
    expect(read).toHaveBeenCalledTimes(2);
    stop();
  });
});
