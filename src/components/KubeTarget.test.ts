import { describe, expect, it } from 'vitest';
import { targetProd } from './KubeTarget';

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
